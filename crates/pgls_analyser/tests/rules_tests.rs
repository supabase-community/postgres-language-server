#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use core::slice;
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    fs::read_to_string,
    path::Path,
    sync::{Arc, OnceLock},
};

use dir_test::{Fixture, dir_test};
use pgls_analyse::{AnalysisFilter, Applicability, RuleFilter};
use pgls_analyser::{
    AnalysableStatement, Analyser, AnalyserConfig, AnalyserParams, LinterDiagnostic, LinterOptions,
    RuleFix, UnparsableStatement,
};
use pgls_console::StdDisplay;
use pgls_diagnostics::PrintDiagnostic;
use pgls_migrations::{Direction, Unit};
use pgls_text_edit::RangeEdit;
use pgls_text_size::{TextRange, TextSize};

static TYPECHECK_CATALOG: OnceLock<Arc<pgls_catalog::CatalogBase>> = OnceLock::new();

fn typecheck_catalog() -> Arc<pgls_catalog::CatalogBase> {
    TYPECHECK_CATALOG
        .get_or_init(|| {
            let database_url = pgls_test_utils::db::database_url().unwrap_or_else(|error| panic!("{error}"));
            let runtime = tokio::runtime::Runtime::new().expect("failed to create test database runtime");
            let snapshot = runtime.block_on(async {
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .connect(&database_url)
                    .await
                    .unwrap_or_else(|error| {
                        panic!(
                            "typecheck specs need the test database at {database_url}; run `just db` ({error})"
                        )
                    });
                pgls_catalog::Snapshot::load(&pool).await.unwrap_or_else(|error| {
                    panic!(
                        "typecheck specs need the test database at {database_url}; run `just db` ({error})"
                    )
                })
            });
            Arc::new(pgls_catalog::CatalogBase::new(Arc::new(builtin_snapshot(snapshot))))
        })
        .clone()
}

fn builtin_snapshot(mut snapshot: pgls_catalog::Snapshot) -> pgls_catalog::Snapshot {
    let is_builtin = pgls_catalog::Schema::is_builtin;

    snapshot.schemas.retain(|schema| is_builtin(&schema.name));
    snapshot.schemas.push(pgls_catalog::Schema {
        name: "public".into(),
        ..Default::default()
    });
    snapshot.tables.retain(|table| is_builtin(&table.schema));
    snapshot
        .functions
        .retain(|function| is_builtin(&function.schema));
    snapshot.types.retain(|ty| is_builtin(&ty.schema));
    snapshot
        .columns
        .retain(|column| is_builtin(&column.schema_name));
    snapshot
        .policies
        .retain(|policy| is_builtin(&policy.schema_name));
    snapshot
        .triggers
        .retain(|trigger| is_builtin(&trigger.table_schema));
    snapshot.indexes.retain(|index| is_builtin(&index.schema));
    snapshot
        .sequences
        .retain(|sequence| is_builtin(&sequence.schema));
    snapshot
        .extensions
        .retain(|extension| extension.schema.as_deref().is_some_and(is_builtin));
    snapshot.roles.clear();
    let builtin_type_ids = snapshot
        .types
        .iter()
        .map(|ty| ty.id)
        .collect::<HashSet<_>>();
    // Casts are global catalog entries; retain only casts whose endpoint types are built-ins.
    snapshot.casts.retain(|cast| {
        builtin_type_ids.contains(&cast.source) && builtin_type_ids.contains(&cast.target)
    });
    snapshot
        .operators
        .retain(|operator| is_builtin(&operator.schema));
    snapshot
}

#[dir_test(
    dir: "$CARGO_MANIFEST_DIR/tests/specs",
    glob: "**/*.sql",
    loader: read_to_string,
)]
#[dir_test_attr(#[allow(non_snake_case, reason = "test names come from camelCase rule directories")])]
fn rule_test(fixture: Fixture<std::io::Result<String>>) {
    let full_path = fixture.path();
    let input_file = Path::new(full_path);

    let (group, rule, fname) = parse_test_path(input_file);

    let rule_filter = RuleFilter::Rule(group.as_str(), rule.as_str());
    let filter = AnalysisFilter {
        enabled_rules: Some(slice::from_ref(&rule_filter)),
        ..Default::default()
    };

    let query = fixture
        .content()
        .as_ref()
        .unwrap_or_else(|_| panic!("Failed to read file: {full_path} "))
        .clone();

    let options = Spec {
        rule: &rule,
        query: &query,
    }
    .options();
    let analyser = Analyser::new(AnalyserConfig {
        options: &options,
        filter,
    });
    let is_typecheck = group == pgls_analyser::TYPECHECK_GROUP;
    let catalog = spec_catalog(&query, is_typecheck);

    let results = analyse(&analyser, &query, is_typecheck, catalog.clone());

    let mut snapshot = String::new();
    write_snapshot(&mut snapshot, query.as_str(), results.as_slice());

    insta::with_settings!({
        prepend_module_to_snapshot => false,
        snapshot_path => input_file.parent().unwrap(),
    }, {
        insta::assert_snapshot!(fname, snapshot);
    });

    let expectation = Expectation::from_file(&query);
    expectation.assert(results.as_slice());

    assert_fixes_converge(&analyser, &query, is_typecheck, catalog);
}

/// A spec of a lint rule: the rule and the SQL of its file.
struct Spec<'a> {
    rule: &'a str,
    query: &'a str,
}

impl Spec<'_> {
    /// The linter options of the spec. A `-- options: <json>` line sets the options of its rule,
    /// e.g. `-- options: {"report": "possible"}`: they are read as `linter.rules.<rule>.options`
    /// of the configuration and passed to the analyser like the workspace does.
    fn options(&self) -> LinterOptions {
        let mut options = LinterOptions::default();
        let Some(json) = self
            .query
            .lines()
            .find_map(|line| line.strip_prefix("-- options:"))
        else {
            return options;
        };
        let rule_options: serde_json::Value =
            serde_json::from_str(json).expect("the options are JSON");
        let rule = serde_json::json!({ "level": "warn", "options": rule_options });
        let rules: pgls_configuration::Rules = serde_json::from_value(serde_json::Value::Object(
            [(self.rule.to_owned(), rule)].into_iter().collect(),
        ))
        .expect("the options of the rule");
        pgls_configuration::LinterRuleSettings::new(&rules, &Default::default())
            .push_to_analyser_rules(&pgls_analyser::METADATA, &mut options.rules);
        options
    }
}

/// A spec of a lint rule can set the server version with a `-- server_version: <major>` line.
/// Its rules then see an otherwise empty database snapshot of that version.
fn server_version_catalog(query: &str) -> Option<Arc<pgls_catalog::CatalogBase>> {
    let major = query.lines().find_map(|line| {
        line.trim()
            .strip_prefix("-- server_version:")
            .map(|major| major.trim().parse().expect("a major version"))
    })?;
    let snapshot = pgls_catalog::Snapshot {
        version: pgls_catalog::Version {
            version_num: Some(major * 10000),
            major_version: Some(major),
            ..Default::default()
        },
        ..Default::default()
    };
    Some(Arc::new(pgls_catalog::CatalogBase::new(Arc::new(snapshot))))
}

/// The catalog of a spec: the built-in catalog of the test database for typecheck specs and for
/// specs with a `-- catalog: builtin` line. A `-- server_version_num: 110000` line makes it the
/// catalog of that server version, since the test database can be of any version. Other specs
/// get the catalog of [`server_version_catalog`], if any.
fn spec_catalog(query: &str, is_typecheck: bool) -> Option<Arc<pgls_catalog::CatalogBase>> {
    let directive = |name: &str| {
        query
            .lines()
            .find_map(|line| line.trim().strip_prefix(name).map(str::trim))
    };
    if !is_typecheck && directive("-- catalog:") != Some("builtin") {
        return server_version_catalog(query);
    }
    let catalog = typecheck_catalog();
    let Some(version) = directive("-- server_version_num:") else {
        return Some(catalog);
    };
    let version_num: i64 = version
        .parse()
        .unwrap_or_else(|_| panic!("Invalid server_version_num `{version}`"));
    let mut snapshot = pgls_catalog::Snapshot::clone(catalog.snapshot());
    snapshot.version.version_num = Some(version_num);
    snapshot.version.major_version = Some(version_num / 10_000);
    Some(Arc::new(pgls_catalog::CatalogBase::new(Arc::new(snapshot))))
}

fn analyse(
    analyser: &Analyser,
    query: &str,
    is_typecheck: bool,
    catalog: Option<Arc<pgls_catalog::CatalogBase>>,
) -> Vec<LinterDiagnostic> {
    let split = pgls_statement_splitter::split(query);

    // Statements that don't parse are passed on as such, like the workspace does. Like there,
    // placeholders such as psql variables are parsed as parameters. The statements of a SQL or
    // PL/pgSQL function body follow the function, with its parameters and variables in scope.
    let mut stmts = Vec::new();
    let mut unparsable = Vec::new();
    for r in &split.ranges {
        let text = &query[*r];
        // psql variables (`:name`, `:'name'`) become positional parameters, as in the workspace.
        let conversion = pgls_lexer::convert_to_positional_params_with_metadata(text);
        match pgls_query::parse(&conversion.sql) {
            Ok(ast) => {
                let root = ast.into_root().expect("Failed to convert AST to root node");
                let body = AnalysableStatement::function_body(&root, text, *r);
                stmts.push(
                    AnalysableStatement::new(root, *r)
                        .with_sql(text)
                        .with_identifier_parameters(conversion.has_identifier_parameters)
                        .with_unknown_values(!conversion.string_replacements.is_empty()),
                );
                stmts.extend(body);
            }
            Err(_) => unparsable.push(UnparsableStatement {
                range: *r,
                sql: text.to_owned(),
            }),
        }
    }

    // Like the workspace, the fixes that don't keep the SQL valid are not used.
    analyser
        .analyse(AnalyserParams {
            stmts,
            unparsable,
            catalog_base: catalog,
            search_path: vec!["public".into()],
            typecheck: is_typecheck,
            sections: migration_sections(query),
            ..Default::default()
        })
        .diagnostics
        .into_iter()
        .map(|diagnostic| {
            let fix = diagnostic
                .get_fix()
                .filter(|fix| fix.keeps_sql_valid(query, &split.ranges))
                .cloned();
            diagnostic.maybe_fix(fix)
        })
        .collect()
}

/// Applies all fixes, safe and unsafe, until none is left, like `check --fix --unsafe`. That must
/// end: a fixed statement must not get the same fix again.
fn assert_fixes_converge(
    analyser: &Analyser,
    query: &str,
    is_typecheck: bool,
    catalog: Option<Arc<pgls_catalog::CatalogBase>>,
) {
    let mut code = query.to_string();
    for _ in 0..10 {
        let diagnostics = analyse(analyser, &code, is_typecheck, catalog.clone());
        let mut fixes: Vec<&RuleFix> = diagnostics
            .iter()
            .filter_map(LinterDiagnostic::get_fix)
            .collect();
        fixes.sort_by_key(|fix| fix.range().map(TextRange::start));
        let mut edits: Vec<RangeEdit> = Vec::new();
        for fix in fixes {
            let overlaps = edits
                .last()
                .zip(fix.range())
                .is_some_and(|(previous, range)| range.start() <= previous.range.end());
            if !overlaps {
                edits.extend_from_slice(fix.edits());
            }
        }
        if edits.is_empty() {
            return;
        }
        code = RangeEdit::apply_all(&code, TextSize::from(0), &edits)
            .expect("the fixes don't fit the text");
    }
    panic!("the fixes still change the input after 10 passes:\n{code}");
}

/// The migration sections of the file, each starting at a `-- section: up` or
/// `-- section: down transaction:false` line. Like dbmate, each section is sent to Postgres as
/// one query, unless `queries:separate` follows, like goose without `StatementBegin`.
fn migration_sections(query: &str) -> Vec<Unit> {
    let mut sections: Vec<Unit> = Vec::new();
    let mut one_query = Vec::new();
    let mut offset = 0;
    for line in query.split_inclusive('\n') {
        let start = TextSize::from(offset as u32);
        offset += line.len();
        let Some(section) = line.trim_end().strip_prefix("-- section:") else {
            continue;
        };
        let mut words = section.split_whitespace();
        let direction = match words.next() {
            Some("up") => Direction::Up,
            Some("down") => Direction::Down,
            other => panic!("Unknown section direction `{other:?}`"),
        };
        let mut transaction = true;
        let mut separate = false;
        for option in words {
            match option {
                "transaction:false" => transaction = false,
                "queries:separate" => separate = true,
                other => panic!("Unknown section option `{other}`"),
            }
        }
        if let Some(previous) = sections.last_mut() {
            previous.range = TextRange::new(previous.range.start(), start);
        }
        sections.push(Unit {
            range: TextRange::new(start, TextSize::from(query.len() as u32)),
            direction,
            transaction,
            queries: Vec::new(),
        });
        one_query.push(!separate);
    }
    for (section, one_query) in sections.iter_mut().zip(one_query) {
        if one_query {
            section.queries = vec![section.range];
        }
    }
    sections
}

fn parse_test_path(path: &Path) -> (String, String, String) {
    let mut comps: Vec<&str> = path
        .components()
        .map(|c| c.as_os_str().to_str().unwrap())
        .collect();

    let fname = comps.pop().unwrap();
    let rule = comps.pop().unwrap();
    let group = comps.pop().unwrap();

    (group.into(), rule.into(), fname.into())
}

fn write_snapshot(snapshot: &mut String, query: &str, diagnostics: &[LinterDiagnostic]) {
    writeln!(snapshot, "# Input").unwrap();
    writeln!(snapshot, "```").unwrap();
    writeln!(snapshot, "{query}").unwrap();
    writeln!(snapshot, "```").unwrap();
    writeln!(snapshot).unwrap();

    if !diagnostics.is_empty() {
        writeln!(snapshot, "# Diagnostics").unwrap();
        for diagnostic in diagnostics {
            let printer = PrintDiagnostic::simple(diagnostic);

            writeln!(snapshot, "{}", StdDisplay(printer)).unwrap();
            writeln!(snapshot).unwrap();

            if let Some(fix) = diagnostic.get_fix() {
                write_fix(snapshot, query, fix);
            }
        }
    }
}

/// Writes the input with the fix applied. A fix must keep the input valid SQL, with its
/// placeholders read as parameters.
fn write_fix(snapshot: &mut String, query: &str, fix: &RuleFix) {
    let applicability = match fix.applicability {
        Applicability::Always => "safe",
        Applicability::MaybeIncorrect => "unsafe",
    };
    let fixed = fix
        .apply(query)
        .expect("the edits of the fix don't fit the input");
    let parses =
        |sql: &str| pgls_query::parse(&pgls_lexer::convert_to_positional_params(sql)).is_ok();
    if parses(query) {
        assert!(
            parses(&fixed),
            "the fix `{}` produces invalid SQL:\n{fixed}",
            fix.message
        );
    }

    writeln!(snapshot, "## Fix ({applicability}): {}", fix.message).unwrap();
    writeln!(snapshot, "```").unwrap();
    writeln!(snapshot, "{fixed}").unwrap();
    writeln!(snapshot, "```").unwrap();
    writeln!(snapshot).unwrap();
}

enum Expectation {
    NoDiagnostics,
    Diagnostics(Vec<(String, usize)>),
}

impl Expectation {
    fn from_file(content: &str) -> Self {
        let mut multiple_of: HashMap<&str, i32> = HashMap::new();
        for line in content.lines() {
            if line.contains("expect_no_diagnostics") {
                if !multiple_of.is_empty() {
                    panic!(
                        "Cannot use both `expect_no_diagnostics` and `expect_` in the same test"
                    );
                }
                return Self::NoDiagnostics;
            }

            if line.contains("expect_") && !line.contains("expect_no_diagnostics") {
                let kind = line
                    .splitn(3, "_")
                    .last()
                    .expect("Use pattern: `-- expect_<category>`")
                    .trim();

                *multiple_of.entry(kind).or_insert(0) += 1;
            }
        }

        if !multiple_of.is_empty() {
            return Self::Diagnostics(
                multiple_of
                    .into_iter()
                    .map(|(k, v)| (k.into(), v as usize))
                    .collect(),
            );
        }

        panic!(
            "No expectation found in the test file. Use `-- expect_no_diagnostics` or `-- expect_<category>`"
        );
    }

    fn assert(&self, diagnostics: &[LinterDiagnostic]) {
        match self {
            Self::NoDiagnostics => {
                if !diagnostics.is_empty() {
                    panic!("This test should not have any diagnostics.");
                }
            }
            Self::Diagnostics(expected) => {
                let mut counts: HashMap<&str, usize> = HashMap::new();
                for diag in diagnostics {
                    *counts.entry(diag.get_category_name()).or_insert(0) += 1;
                }

                for (kind, expected_count) in expected {
                    let actual_count = counts.get(kind.as_str()).copied().unwrap_or(0);
                    if actual_count != *expected_count {
                        panic!(
                            "Expected {expected_count} diagnostics of kind `{kind}`, but found {actual_count}."
                        );
                    }
                }
            }
        }
    }
}
