//! Runs the type-check rules, and the lint rules that only report what Postgres rejects, over
//! Postgres' own regression suite of every supported version (`pgls_postgres_regress`), against
//! the catalog of a fresh database on that version.
//!
//! A finding on a statement Postgres accepted is a false positive and fails the test. Findings on
//! statements Postgres rejected are snapshotted per version, so a change in what we detect shows
//! up in review.
//!
//! The bodies of SQL and PL/pgSQL functions are analysed like the workspace does it: right after
//! the `CREATE FUNCTION`, with the function's parameters and variables in scope. A finding in the
//! body of a function Postgres accepted is a false positive too.
//!
//! The output columns that the resolver infers for the statements that return rows are compared
//! with the types Postgres described for them, see [`output_types_agree_with_postgres`], and the
//! catalog after each file with the objects of the database, see [`catalog_agrees_with_postgres`].
//! Rewrites of those columns that keep their type in Postgres must keep it in the resolver too,
//! see [`inferred_types_survive_rewrites`].

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::{collections::BTreeMap, sync::Arc};

use pgls_analyse::{AnalysisFilter, RuleFilter};
use pgls_analyser::{
    AnalysableStatement, AnalysedFileContext, Analyser, AnalyserConfig, AnalyserParams,
    LinterOptions, ResolveOptions, TYPECHECK_GROUP, UnparsableStatement, Walk, WalkParams,
    walk_statements,
};
use pgls_catalog::{
    Catalog, CatalogBase, CatalogCode, Decision, FunctionKind, Lookup, RelationKind, Snapshot,
    Type, TypeKind,
};
use pgls_console::StdDisplay;
use pgls_diagnostics::{Diagnostic, PrintDiagnostic};
use pgls_postgres_regress::{DatabaseObject, File, Verdict, Version};
use pgls_query::{Node, NodeEnum, protobuf};
use pgls_text_size::{TextRange, TextSize};
use rayon::prelude::*;

/// Findings on statements Postgres accepted only because an earlier statement of the file failed,
/// or in PL/pgSQL bodies, which Postgres checks only when the function runs, on errors that the
/// test expects then. The linter assumes every statement succeeds, like a migration that stops at
/// the first error. Also the functions that a test declares more stable than they are on
/// purpose, which Postgres doesn't check.
const KNOWN_ARTEFACTS: &[(&str, &str, &str)] = &[
    (
        "triggers",
        "argstr := argstr || TG_argv[i]",
        "`ALTER TABLE main_table DROP COLUMN b` is rolled back, so the trigger function of \
         `main_view` still finds `b`",
    ),
    (
        "plpgsql",
        "create function excpt_test",
        "`excpt_test1` and `excpt_test2` test that `SQLSTATE` and `SQLERRM` are only in \
         exception handlers, which Postgres checks when they run",
    ),
    (
        "plpgsql",
        "declare x int;\nbegin\n  foreach x slice 1 in array $1",
        "`foreach_test` tests that `FOREACH ... SLICE` into an integer variable fails when it runs",
    ),
    (
        "plpgsql",
        "declare x int := 42;\nbegin\n  return x;",
        "`compos()` tests that returning an integer variable from a function returning \
         `compostype` fails when it runs",
    ),
    (
        "plpgsql",
        "begin\n  return (1, 'hello');\nend",
        "`compos()` tests that returning a row of an integer and an unknown literal from a \
         function returning `compostype` fails when it runs",
    ),
    (
        "plpgsql",
        "rc constant refcursor;\nbegin\n    open rc",
        "`constant_refcursor()` tests that `OPEN` of a `CONSTANT` refcursor without a value fails \
         when it runs",
    ),
    (
        "returning",
        "RETURNING new.f1, new.f4 INTO new.f1, new.f4;  -- should fail",
        "`joinview_upd_trig_fn` tests that `new.f1` in `RETURNING` is ambiguous between the \
         field of `NEW` and the new row, which PL/pgSQL raises when it runs",
    ),
    (
        "transactions",
        "writetest",
        "`DROP TABLE writetest` fails in a read-only session, so the table still exists",
    ),
    (
        "foreign_key",
        "insert into fktable2 values (4, 5)",
        "`CREATE TEMP TABLE fktable2 (fk int references pktable ENFORCED NOT ENFORCED)` fails, so \
         no temporary `fktable2` shadows the one created later",
    ),
    (
        "constraints",
        "UPDATE notnull_tbl1 SET a = 100 WHERE b = 1",
        "`ALTER COLUMN a ADD GENERATED ALWAYS AS IDENTITY` fails because `a` has an invalid NOT \
         NULL constraint, so `a` is no identity column",
    ),
    (
        "vacuum",
        "CREATE FUNCTION wrap_do_analyze",
        "`wrap_do_analyze` is declared IMMUTABLE so that an index expression can call the \
         VOLATILE `do_analyze`, to test `ANALYZE` while an index is built",
    ),
    (
        "sqljson",
        "CREATE FUNCTION mood_to_json",
        "`mood_to_json` is declared IMMUTABLE while `to_json` is STABLE, for a cast that the test \
         needs",
    ),
    (
        "copy2",
        "create function check_con_function",
        "`check_con_function` is declared IMMUTABLE while `row_to_json` is STABLE, for a check \
         constraint that the test needs",
    ),
];

/// Known false positives in the bodies of functions Postgres accepted: the file, a snippet of
/// the function, the rule, and the root cause. Remove an entry once it is fixed; an entry that
/// matches nothing fails the test.
const KNOWN_FALSE_POSITIVES: &[(&str, &str, &str, &str)] = &[];

#[test]
fn typecheck_reports_nothing_postgres_accepts() {
    let mut false_positives = Vec::new();
    let mut fixed = vec![true; KNOWN_FALSE_POSITIVES.len()];
    for version in pgls_postgres_regress::versions() {
        let catalog = catalog(&version);
        let files = version.files();
        let checked = files
            .par_iter()
            .map(|file| check(&catalog, file))
            .collect::<Vec<_>>();
        let analysed = Analysed {
            statements: files.iter().map(|x| x.statements.len()).sum(),
            body_statements: checked.iter().map(|x| x.body_statements).sum(),
        };
        let mut rejected = Vec::new();
        let mut artefacts = Vec::new();
        let mut known_false_positives = Vec::new();
        for finding in checked.into_iter().flat_map(|x| x.findings) {
            match &finding.verdict {
                Verdict::Accepted => {
                    if let Some(reason) = known_artefact(&finding) {
                        artefacts.push(format!("{}\n  {reason}", finding.location()));
                    } else if let Some(index) = known_false_positive(&finding) {
                        fixed[index] = false;
                        let (_, _, _, reason) = KNOWN_FALSE_POSITIVES[index];
                        known_false_positives.push(format!(
                            "{} {}\n  {reason}",
                            finding.location(),
                            finding.rule
                        ));
                    } else {
                        false_positives.push(format!(
                            "{}/{}: {}\n  {}\n  {}",
                            version.major,
                            finding.location(),
                            finding.rule,
                            finding.message,
                            truncate(&finding.sql, 300)
                        ));
                    }
                }
                Verdict::Rejected(state) => rejected.push((state.clone(), finding)),
                Verdict::Skipped => {}
            }
        }
        insta::assert_snapshot!(
            format!("typecheck_{}", version.major),
            report(
                &version,
                &analysed,
                &rejected,
                &artefacts,
                &known_false_positives
            )
        );
    }
    assert!(
        false_positives.is_empty(),
        "{} findings on statements Postgres accepted:\n\n{}",
        false_positives.len(),
        false_positives.join("\n\n")
    );
    let fixed = KNOWN_FALSE_POSITIVES
        .iter()
        .zip(fixed)
        .filter(|(_, fixed)| *fixed)
        .map(|((file, needle, rule, _), _)| format!("{file} {rule} `{needle}`"))
        .collect::<Vec<_>>();
    assert!(
        fixed.is_empty(),
        "known false positives that no longer occur, remove them from KNOWN_FALSE_POSITIVES:\n{}",
        fixed.join("\n")
    );
}

struct Analysed {
    statements: usize,
    /// The statements in function bodies.
    body_statements: usize,
}

struct Checked {
    findings: Vec<Finding>,
    body_statements: usize,
}

struct Finding {
    file: String,
    /// Where the statement starts.
    line: usize,
    col: usize,
    /// Whether the finding is in the body of a function.
    in_body: bool,
    rule: String,
    message: String,
    verdict: Verdict,
    sql: String,
}

impl Finding {
    fn location(&self) -> String {
        let body = if self.in_body { " (body)" } else { "" };
        format!("{}.sql:{}:{}{body}", self.file, self.line, self.col)
    }
}

fn catalog(version: &Version) -> Arc<CatalogBase> {
    let snapshot: Snapshot = serde_json::from_str(&version.catalog_json())
        .unwrap_or_else(|e| panic!("parse the catalog of {}: {e}", version.major));
    Arc::new(CatalogBase::new(Arc::new(snapshot)))
}

/// Lints a file like the workspace does: statements our parser doesn't understand (newer syntax)
/// are passed on as unparsable.
fn check(catalog: &Arc<CatalogBase>, file: &File) -> Checked {
    let options = LinterOptions::default();
    let rules = [
        RuleFilter::Group(TYPECHECK_GROUP),
        RuleFilter::Rule("correctness", "banDuplicateColumnAssignments"),
        RuleFilter::Rule("correctness", "invalidFormatString"),
    ];
    let analyser = Analyser::new(AnalyserConfig {
        options: &options,
        filter: AnalysisFilter {
            disabled_rules: TYPECHECK_ADVICE_RULES,
            ..AnalysisFilter::from_enabled_rules(&rules)
        },
    });
    let Statements {
        stmts,
        unparsable,
        bodies,
    } = Statements::of(file, &file.statements);
    let diagnostics = analyser
        .analyse(AnalyserParams {
            stmts,
            unparsable,
            catalog_base: Some(catalog.clone()),
            search_path: vec!["public".into()],
            typecheck: true,
            ..Default::default()
        })
        .diagnostics;
    let findings = diagnostics
        .iter()
        .map(|diagnostic| {
            let span = diagnostic.location().span.expect("findings have a span");
            let statement = file
                .statements
                .iter()
                .find(|x| x.range.contains_inclusive(span.start()))
                .expect("findings are inside a statement");
            let (line, col) = file.line_col(statement);
            Finding {
                file: file.name.clone(),
                line,
                col,
                in_body: bodies
                    .iter()
                    .any(|body| body.contains_inclusive(span.start())),
                rule: diagnostic
                    .get_category_name()
                    .trim_start_matches("lint/")
                    .to_owned(),
                message: format!("{}", StdDisplay(PrintDiagnostic::simple(diagnostic)))
                    .replace('\n', " "),
                verdict: statement.verdict.clone(),
                sql: file.sql(statement).to_owned(),
            }
        })
        .collect();
    Checked {
        findings,
        body_statements: bodies.len(),
    }
}

/// The statements of a file as the workspace analyses them: statements our parser doesn't
/// understand (newer syntax) are passed on as unparsable, and the statements of the body of a SQL
/// or PL/pgSQL function follow its `CREATE FUNCTION`.
struct Statements {
    stmts: Vec<AnalysableStatement>,
    unparsable: Vec<UnparsableStatement>,
    /// The ranges of the statements in function bodies.
    bodies: Vec<TextRange>,
}

impl Statements {
    /// The statements of `file` among `statements`, in file order.
    fn of<'a>(
        file: &File,
        statements: impl IntoIterator<Item = &'a pgls_postgres_regress::Statement>,
    ) -> Self {
        let mut stmts = Vec::new();
        let mut unparsable = Vec::new();
        let mut bodies = Vec::new();
        for statement in statements {
            let sql = file.sql(statement);
            match parse(sql) {
                Ok(Some((root, has_identifier_parameters))) => {
                    let body = AnalysableStatement::function_body(&root, sql, statement.range);
                    stmts.push(
                        AnalysableStatement::new(root, statement.range)
                            .with_sql(sql)
                            .with_identifier_parameters(has_identifier_parameters),
                    );
                    bodies.extend(body.iter().map(|x| x.range));
                    stmts.extend(body);
                }
                Ok(None) => {}
                Err(()) => unparsable.push(UnparsableStatement {
                    range: statement.range,
                    sql: sql.to_owned(),
                }),
            }
        }
        Statements {
            stmts,
            unparsable,
            bodies,
        }
    }

    /// The statements of `file` that Postgres accepted, which are those that changed the
    /// database. The statements that Postgres skipped didn't run either, like transaction
    /// control, so the others ran outside of transaction blocks.
    fn accepted(file: &File) -> Self {
        Self::of(
            file,
            file.statements
                .iter()
                .filter(|statement| statement.verdict == Verdict::Accepted),
        )
    }

    /// Walks the statements like lint does, from the catalog of a fresh database.
    fn walk(
        &self,
        catalog: &Arc<CatalogBase>,
        visit: impl FnMut(&AnalysableStatement, &AnalysedFileContext),
    ) -> Walk {
        let statement_ranges = self.top_level_ranges();
        let search_path = ["public".to_owned()];
        walk_statements(
            WalkParams {
                stmts: &self.stmts,
                unparsable: &self.unparsable,
                statement_ranges: &statement_ranges,
                catalog_base: Some(catalog.clone()),
                search_path: &search_path,
                sections: &[],
                end: TextSize::from(u32::MAX),
                best_effort: false,
                from: None,
                checkpoints: &[],
                resolve: ResolveOptions::default(),
                should_stop: &|| false,
            },
            visit,
        )
    }

    /// The ranges of the top-level statements, parsed or not, in order.
    fn top_level_ranges(&self) -> Vec<TextRange> {
        let mut ranges = self
            .stmts
            .iter()
            .filter(|stmt| stmt.function.is_none())
            .map(|stmt| stmt.range)
            .chain(self.unparsable.iter().map(|x| x.range))
            .collect::<Vec<_>>();
        ranges.sort_unstable_by_key(|range| range.start());
        ranges
    }
}

/// The root of a statement, and whether it has psql identifier parameters. `Err` if it doesn't
/// parse, `None` if it isn't a single statement.
fn parse(sql: &str) -> Result<Option<(NodeEnum, bool)>, ()> {
    // psql variables (`:name`, `:'name'`) become positional parameters, as in the workspace.
    let conversion = pgls_lexer::convert_to_positional_params_with_metadata(sql);
    let ast = pgls_query::parse(&conversion.sql).map_err(|_| ())?;
    Ok(ast
        .into_root()
        .map(|root| (root, conversion.has_identifier_parameters)))
}

fn known_false_positive(finding: &Finding) -> Option<usize> {
    KNOWN_FALSE_POSITIVES
        .iter()
        .position(|(file, needle, rule, _)| {
            finding.in_body
                && finding.file == *file
                && finding.rule == *rule
                && finding.sql.contains(needle)
        })
}

fn known_artefact(finding: &Finding) -> Option<&'static str> {
    KNOWN_ARTEFACTS
        .iter()
        .find(|(file, needle, _)| finding.file == *file && finding.sql.contains(needle))
        .map(|(_, _, reason)| *reason)
}

/// A summary per rule and SQLSTATE, the known artefacts and false positives, then one line per
/// finding on a rejected statement.
fn report(
    version: &Version,
    analysed: &Analysed,
    rejected: &[(String, Finding)],
    artefacts: &[String],
    false_positives: &[String],
) -> String {
    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for (state, finding) in rejected {
        *counts.entry((&finding.rule, state)).or_default() += 1;
    }
    let mut report = format!(
        "{}: {} statements and {} in function bodies, {} findings on statements Postgres rejected\n\n",
        version.tag,
        analysed.statements,
        analysed.body_statements,
        rejected.len()
    );
    for ((rule, state), count) in counts {
        report.push_str(&format!("{rule} {state}: {count}\n"));
    }
    if !artefacts.is_empty() {
        report.push_str("\nKnown artefacts\n");
        for artefact in artefacts {
            report.push_str(&format!("{artefact}\n"));
        }
    }
    if !false_positives.is_empty() {
        report.push_str("\nKnown false positives\n");
        for false_positive in false_positives {
            report.push_str(&format!("{false_positive}\n"));
        }
    }
    report.push_str("\nFindings\n");
    let mut findings = rejected.iter().collect::<Vec<_>>();
    findings.sort_by(|(_, a), (_, b)| {
        (&a.file, a.line, a.col, &a.rule).cmp(&(&b.file, b.line, b.col, &b.rule))
    });
    for (state, finding) in findings {
        report.push_str(&format!(
            "{} {state} {}\n",
            finding.location(),
            finding.rule
        ));
    }
    report
}

fn truncate(sql: &str, max: usize) -> String {
    if sql.chars().count() <= max {
        sql.into()
    } else {
        format!("{}…", sql.chars().take(max).collect::<String>())
    }
}

/// The rules over whole PL/pgSQL functions, which report advice on functions Postgres accepts,
/// like unreachable code.
const PLPGSQL_FUNCTION_RULES: &[RuleFilter<'static>] = &[
    RuleFilter::Rule("correctness", "noUnreachableCode"),
    RuleFilter::Rule("correctness", "noReraiseOutsideHandler"),
    RuleFilter::Rule("correctness", "noStackedDiagnosticsOutsideHandler"),
    RuleFilter::Rule("correctness", "noLabeledExpression"),
    RuleFilter::Rule("correctness", "noQueryInExpression"),
    RuleFilter::Rule("correctness", "noMultiColumnExpression"),
    RuleFilter::Rule("performance", "preferAssignment"),
    RuleFilter::Rule("style", "noRefcursorName"),
    RuleFilter::Rule("correctness", "noTransactionControlInFunction"),
    RuleFilter::Rule("correctness", "noCopyClientInFunction"),
    RuleFilter::Rule("correctness", "requireSelectInto"),
    RuleFilter::Rule("correctness", "noIntoWithoutReturning"),
    RuleFilter::Rule("correctness", "noWriteInStableFunction"),
    RuleFilter::Rule("typecheck", "noConstantAssignment"),
    RuleFilter::Rule("correctness", "requireReturn"),
    RuleFilter::Rule("style", "noShadowedParameters"),
    RuleFilter::Rule("style", "noShadowedVariables"),
    RuleFilter::Rule("style", "noReservedKeywordNames"),
    RuleFilter::Rule("correctness", "noUnusedVariables"),
    RuleFilter::Rule("correctness", "noUnreadVariables"),
    RuleFilter::Rule("correctness", "noUnusedParameters"),
    RuleFilter::Rule("correctness", "noUnreadParameters"),
    RuleFilter::Rule("correctness", "noUnassignedOutParameters"),
    RuleFilter::Rule("correctness", "noAutomaticVariableAssignment"),
    RuleFilter::Rule("performance", "noCompositeOutParameter"),
    RuleFilter::Rule("security", "noUnsafeDynamicSql"),
    RuleFilter::Rule("correctness", "noUndefinedExecuteParameters"),
    RuleFilter::Rule("correctness", "noUnusedExecuteParameters"),
    RuleFilter::Rule("performance", "noConstantExecute"),
    RuleFilter::Rule("typecheck", "intoTargetMismatch"),
    RuleFilter::Rule("performance", "noImplicitAssignmentCast"),
    RuleFilter::Rule("correctness", "noUnassignedRecord"),
    RuleFilter::Rule("performance", "preferLowerVolatility"),
];

/// The typecheck rules of [`PLPGSQL_FUNCTION_RULES`], which report functions Postgres accepts.
const TYPECHECK_ADVICE_RULES: &[RuleFilter<'static>] =
    &[RuleFilter::Rule("typecheck", "intoTargetMismatch")];

/// Why the rules over whole PL/pgSQL functions are right where they report on Postgres'
/// regression suite: the file, a text of the function, and the reason.
const PLPGSQL_FUNCTION_FINDINGS: &[(&str, &str, &str)] = &[
    (
        "plpgsql",
        "create function missing_return_expr()",
        "tests the error `control reached end of function without RETURN`",
    ),
    (
        "object_address",
        "CREATE FUNCTION addr_nsp.trig()",
        "an empty trigger function that the test attaches to list the trigger's address, and \
         never fires",
    ),
    (
        "triggers",
        "create function my_trigger_function()",
        "an empty trigger function for a trigger on a view that Postgres rejects",
    ),
    (
        "triggers",
        "create function trigger_nothing()",
        "an empty trigger function that the test attaches to partitioned tables to check how \
         triggers are created and dropped, and never fires",
    ),
    (
        "triggers",
        "create function trigger_parted_trigfunc()",
        "an empty trigger function that the test leaves attached to an empty table for other \
         tests, and never fires",
    ),
];

/// Runs the rules over whole PL/pgSQL functions on the functions and `DO` blocks Postgres
/// accepted, on the newest version, and snapshots what they report with the reason from
/// [`PLPGSQL_FUNCTION_FINDINGS`], for review: each finding must be right. The analyser checks in
/// debug builds that their spans are in their statement.
#[test]
fn plpgsql_function_rules_on_accepted_functions() {
    let version = pgls_postgres_regress::versions()
        .pop()
        .expect("the regression suite of a version");
    let catalog = catalog(&version);
    let options = LinterOptions::default();
    let analyser = Analyser::new(AnalyserConfig {
        options: &options,
        filter: AnalysisFilter::from_enabled_rules(PLPGSQL_FUNCTION_RULES),
    });
    let mut functions = 0;
    let mut findings = Vec::new();
    for file in version.files() {
        let Statements {
            stmts, unparsable, ..
        } = Statements::accepted(&file);
        functions += stmts
            .iter()
            .filter(|stmt| {
                stmt.function.is_none()
                    && stmt
                        .plpgsql_body()
                        .is_some_and(|body| body.function().is_some())
            })
            .count();
        let ranges: Vec<TextRange> = stmts.iter().map(|stmt| stmt.range).collect();
        let diagnostics = analyser
            .analyse(AnalyserParams {
                stmts,
                unparsable,
                catalog_base: Some(catalog.clone()),
                search_path: vec!["public".into()],
                typecheck: true,
                ..Default::default()
            })
            .diagnostics;
        findings.extend(diagnostics.iter().map(|diagnostic| {
            let span = diagnostic.location().span.expect("findings have a span");
            let (line, _) = file.line_col_at(span.start());
            let finding = format!(
                "{}.sql:{line} {}: {}",
                file.name,
                diagnostic.get_category_name().trim_start_matches("lint/"),
                &file.source[span]
            );
            let statement = ranges
                .iter()
                .find(|range| range.contains_range(span))
                .map(|range| &file.source[*range])
                .expect("findings are in a statement");
            // The findings of the other rules were reviewed in the snapshot without a reason.
            match PLPGSQL_FUNCTION_FINDINGS
                .iter()
                .find(|(name, function, _)| file.name == *name && statement.contains(function))
            {
                Some((_, _, reason)) => format!("{finding}\n  {reason}"),
                None => finding,
            }
        }));
    }
    insta::assert_snapshot!(
        format!("plpgsql_function_rules_{}", version.major),
        format!(
            "{functions} PL/pgSQL functions and DO blocks\n\n{}",
            findings.join("\n")
        )
    );
}

/// Compares the static ports of plpgsql_check's checks with the plpgsql_check extension, see
/// [`plpgsql_check_oracle::plpgsql_check_agrees_with_static_ports`].
#[cfg(target_os = "linux")]
mod plpgsql_check_oracle {
    use std::{
        collections::{BTreeMap, BTreeSet},
        path::Path,
        sync::Arc,
    };

    use pgls_analyse::{AnalysisFilter, RegistryVisitor, RuleFilter, RuleMeta, RuleSource};
    use pgls_analyser::{
        AnalysableStatement, Analyser, AnalyserConfig, AnalyserParams, LinterOptions,
    };
    use pgls_catalog::{CatalogBase, Snapshot, Trigger};
    use pgls_diagnostics::{Diagnostic, PrintDescription};
    use pgls_plpgsql_check::{PlPgSqlCheckDiagnostic, PlPgSqlCheckParams, RuleSites};
    use pgls_postgres_regress::{File, Verdict, Version};
    use pgls_query::NodeEnum;
    use pgls_query_ext::{function_body::Language, plpgsql_body::PlpgsqlBody};
    use pgls_text_size::{TextRange, TextSize};
    use sqlx::{Acquire, PgConnection, PgPool};

    use super::{Statements, catalog, parse, truncate};

    /// libpg_query's copies of Postgres' PL/pgSQL regression files that don't set up what they
    /// use themselves, with the reason.
    const LIBPG_QUERY_SKIPPED: &[(&str, &str)] = &[(
        "plpgsql_copy",
        "copies from and to data files of Postgres' source tree, named by psql variables",
    )];

    /// How many characters of a finding's text or message the report shows.
    const REPORTED_CHARS_MAX: usize = 80;

    /// The rules that report Postgres' errors which plpgsql_check passes on without a check of
    /// its own, by SQLSTATE: the integration shows them under `plpgsql_check`.
    const RULES_OF_SQLSTATES: &[(&str, &str)] = &[
        ("42P01", "unknownRelation"),
        ("42883", "unknownFunction"),
        ("42703", "unknownColumn"),
        ("42702", "ambiguousColumn"),
        ("42704", "unknownType"),
    ];

    /// plpgsql_check's message whose hint tells which rule it is: a conversion that may fail
    /// (`assignmentTypeMismatch`) or one that only costs (`noImplicitAssignmentCast`). Both rules
    /// tell a conversion through text that certainly fails from one that may succeed, which the
    /// hint doesn't, so a finding of either rule at its sites is the same finding.
    const MESSAGE_WITH_RULE_IN_HINT: &str = "target type is different type than source type";

    /// The rules that may report what plpgsql_check reports with [`MESSAGE_WITH_RULE_IN_HINT`].
    const RULES_OF_MESSAGE_WITH_RULE_IN_HINT: &[&str] =
        &["assignmentTypeMismatch", "noImplicitAssignmentCast"];

    /// Compares the static ports of plpgsql_check's checks, the rules with a
    /// `RuleSource::PlpgsqlCheck`, with the plpgsql_check extension, on every PL/pgSQL function
    /// of Postgres' regression suite of the server's major version that Postgres accepted, and of
    /// libpg_query's copies of Postgres' PL/pgSQL regression files.
    ///
    /// Each file runs in a transaction that is rolled back: the statements that change the
    /// catalog, each behind a savepoint, so that a function sees what it saw when Postgres' suite
    /// ran. plpgsql_check checks each function right after its `CREATE`, with every warning class,
    /// and a trigger function at the first `CREATE TRIGGER` that uses it. Every rule runs over
    /// the file like lint does. A plpgsql_check finding that has a rule's category
    /// (`PlPgSqlCheckIssue::rule`) and a finding of that rule at one of its [`RuleSites`] are the
    /// same finding, as in the workspace. So are one with a SQLSTATE of [`RULES_OF_SQLSTATES`],
    /// which the workspace shows under `plpgsql_check`, and a finding of the rule of the SQLSTATE.
    ///
    /// The counts per rule, the plpgsql_check findings that no rule ports, by message, and the
    /// findings of only one side are snapshotted per major version. A gap doesn't fail the test,
    /// a change does: the PR of a port updates the snapshot.
    #[pgls_test_utils::db_test]
    async fn plpgsql_check_agrees_with_static_ports(test_db: PgPool) {
        let major: i32 =
            sqlx::query_scalar("select current_setting('server_version_num')::int / 10000")
                .fetch_one(&test_db)
                .await
                .expect("the server version");
        let version = pgls_postgres_regress::version(major.unsigned_abs())
            .unwrap_or_else(|| panic!("no regression fixtures of Postgres {major}"));
        sqlx::raw_sql(
            "create schema extensions; grant usage on schema extensions to public; \
             create extension plpgsql_check schema extensions;",
        )
        .execute(&test_db)
        .await
        .expect("the test database has the plpgsql_check extension");
        let extension: String = sqlx::query_scalar(
            "select extversion from pg_catalog.pg_extension where extname = 'plpgsql_check'",
        )
        .fetch_one(&test_db)
        .await
        .expect("the version of plpgsql_check");
        let mut oracle = Oracle::new(
            &version,
            Snapshot::load(&test_db).await.expect("a snapshot"),
        );
        let mut conn = test_db.acquire().await.expect("a connection");

        let files = version.files();
        let regress = oracle.compare(&mut conn, files, true).await;
        let libpg_query = oracle
            .compare(&mut conn, Oracle::libpg_query_files(), false)
            .await;

        let skipped = LIBPG_QUERY_SKIPPED
            .iter()
            .map(|(file, reason)| format!("{file} ({reason})"))
            .collect::<Vec<_>>()
            .join(", ");
        insta::assert_snapshot!(
            format!("plpgsql_check_oracle_{}", version.major),
            format!(
                "{}, plpgsql_check {extension}: {regress}\nlibpg_query's PL/pgSQL regression files: \
                 {libpg_query}; skipped {skipped}\n\n{}",
                version.tag,
                oracle.report()
            )
        );
    }

    /// The rules that port checks of plpgsql_check, with the ids of the checks.
    #[derive(Default)]
    struct PortedRules(BTreeMap<&'static str, Vec<&'static str>>);

    impl PortedRules {
        fn collect() -> Self {
            let mut rules = Self::default();
            pgls_analyser::visit_registry(&mut rules);
            rules
        }
    }

    impl RegistryVisitor for PortedRules {
        fn record_rule<R>(&mut self)
        where
            R: RuleMeta + 'static,
        {
            let ids = R::METADATA
                .sources
                .iter()
                .filter_map(|source| match source {
                    RuleSource::PlpgsqlCheck(id) => Some(*id),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                self.0.insert(R::METADATA.name, ids);
            }
        }
    }

    /// A PL/pgSQL function that a file creates, with what plpgsql_check found in it.
    struct CheckedFunction {
        range: TextRange,
        /// The body, with libpg_query's tree of the function if it parses.
        body: Option<Arc<PlpgsqlBody>>,
        diagnostics: Vec<PlPgSqlCheckDiagnostic>,
    }

    /// How often a rule and plpgsql_check report the same finding, and how often only one of them.
    #[derive(Default)]
    struct Counts {
        both: usize,
        extension_only: usize,
        static_only: usize,
    }

    /// A line of the report about a place in a file, which sorts by file and line.
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct ReportLine {
        file: String,
        line: usize,
        text: String,
    }

    impl ReportLine {
        fn new(file: &File, offset: TextSize, text: String) -> Self {
            Self {
                file: file.name.clone(),
                line: file.line_col_at(offset).0,
                text,
            }
        }
    }

    impl std::fmt::Display for ReportLine {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}.sql:{} {}", self.file, self.line, self.text)
        }
    }

    /// A finding of a rule in a function that plpgsql_check checked.
    struct StaticFinding {
        rule: String,
        line: ReportLine,
        /// Whether a plpgsql_check finding is the same finding.
        matched: bool,
    }

    /// The comparison so far.
    struct Oracle {
        catalog: Arc<CatalogBase>,
        /// The snapshot that `pgls_plpgsql_check::check` reads the extension's schema and the
        /// triggers from.
        snapshot: Snapshot,
        ported: PortedRules,
        rules: BTreeMap<String, Counts>,
        /// The plpgsql_check findings without a rule's category, by SQLSTATE and message.
        unmapped: BTreeMap<String, usize>,
        extension_only: Vec<ReportLine>,
        static_findings: Vec<StaticFinding>,
        /// The functions that plpgsql_check didn't check, with the reason.
        unchecked: Vec<ReportLine>,
    }

    impl Oracle {
        fn new(version: &Version, snapshot: Snapshot) -> Self {
            let ported = PortedRules::collect();
            let rules = ported
                .0
                .keys()
                .copied()
                .chain(RULES_OF_SQLSTATES.iter().map(|(_, rule)| *rule))
                .map(|rule| (rule.to_owned(), Counts::default()))
                .collect();
            Self {
                catalog: catalog(version),
                snapshot,
                ported,
                rules,
                unmapped: BTreeMap::new(),
                extension_only: Vec::new(),
                static_findings: Vec::new(),
                unchecked: Vec::new(),
            }
        }

        /// libpg_query's copies of Postgres' PL/pgSQL regression files, without verdicts: every
        /// statement is accepted until it runs.
        fn libpg_query_files() -> Vec<File> {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../pgls_query/vendor/libpg_query/test/sql/plpgsql_regress");
            let mut paths = std::fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("read {}: {e}; run `just setup`", dir.display()))
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|x| x == "sql"))
                .collect::<Vec<_>>();
            paths.sort();
            paths
                .into_iter()
                .filter_map(|path| {
                    let name = path.file_stem()?.to_string_lossy().into_owned();
                    if LIBPG_QUERY_SKIPPED
                        .iter()
                        .any(|(skipped, _)| *skipped == name)
                    {
                        return None;
                    }
                    let raw = std::fs::read_to_string(&path).ok()?;
                    let source = pgls_postgres_regress::preprocess(&raw);
                    let statements = pgls_postgres_regress::split(&source)
                        .into_iter()
                        .map(|range| pgls_postgres_regress::Statement {
                            range,
                            verdict: Verdict::Accepted,
                            output_types: None,
                        })
                        .collect();
                    Some(File {
                        name: format!("libpg_query/{name}"),
                        source,
                        statements,
                        objects: Vec::new(),
                    })
                })
                .collect()
        }

        /// Compares the rules with plpgsql_check on the PL/pgSQL functions of `files`. With
        /// `recorded`, the files have Postgres' verdicts, and only the accepted statements run;
        /// otherwise every statement runs, and those that fail are rejected. Returns how many
        /// functions there were and how many plpgsql_check checked.
        async fn compare(
            &mut self,
            conn: &mut PgConnection,
            files: Vec<File>,
            recorded: bool,
        ) -> String {
            let options = LinterOptions::default();
            let groups = pgls_analyser::METADATA
                .groups()
                .into_iter()
                .map(RuleFilter::Group)
                .collect::<Vec<_>>();
            let analyser = Analyser::new(AnalyserConfig {
                options: &options,
                filter: AnalysisFilter::from_enabled_rules(&groups),
            });
            let (mut functions, mut checked) = (0, 0);
            for mut file in files {
                let (created, checked_functions) = self.check(conn, &mut file, recorded).await;
                functions += created;
                checked += checked_functions.len();
                if checked_functions.is_empty() {
                    continue;
                }
                let Statements {
                    stmts, unparsable, ..
                } = Statements::accepted(&file);
                let diagnostics = analyser
                    .analyse(AnalyserParams {
                        stmts,
                        unparsable,
                        catalog_base: Some(self.catalog.clone()),
                        search_path: vec!["public".into()],
                        typecheck: true,
                        ..Default::default()
                    })
                    .diagnostics;
                for function in &checked_functions {
                    self.add(&file, function, &diagnostics);
                }
            }
            format!("{functions} PL/pgSQL functions, {checked} checked")
        }

        /// Runs the statements of `file` that change the catalog in a transaction that is rolled
        /// back, and checks each PL/pgSQL function with plpgsql_check after its `CREATE`. Returns
        /// how many functions the file creates, and the checked ones.
        async fn check(
            &mut self,
            conn: &mut PgConnection,
            file: &mut File,
            recorded: bool,
        ) -> (usize, Vec<CheckedFunction>) {
            // A PL/pgSQL function names its language, so the statements from the last that
            // mentions it on only run for the triggers of trigger functions.
            let Some(last) = file.statements.iter().rposition(|statement| {
                file.source[statement.range]
                    .to_ascii_lowercase()
                    .contains("plpgsql")
            }) else {
                return (0, Vec::new());
            };
            let mut tx = conn.begin().await.expect("a transaction");
            // Postgres' run cancelled statements after 5 seconds, see `pgls_postgres_regress`.
            sqlx::raw_sql("set local statement_timeout = '5s'; set local lock_timeout = '5s'")
                .execute(&mut *tx)
                .await
                .expect("set the timeouts");
            self.snapshot.triggers.clear();
            let mut created = 0;
            let mut checked = Vec::new();
            // Trigger functions that no trigger uses yet.
            let mut pending: Vec<(TextRange, NodeEnum)> = Vec::new();
            for index in 0..file.statements.len() {
                if index > last && pending.is_empty() {
                    break;
                }
                let statement = &file.statements[index];
                if recorded && statement.verdict != Verdict::Accepted {
                    continue;
                }
                let range = statement.range;
                let sql = &file.source[range];
                // Transaction control would end the file's transaction, and `DEALLOCATE` drop the
                // connection's prepared statements. The rest doesn't change the catalog, which is
                // all that plpgsql_check reads.
                let root = match parse(sql) {
                    Ok(Some((root, _)))
                        if pgls_analyser::is_plain_query(&root)
                            || matches!(
                                root,
                                NodeEnum::TransactionStmt(_)
                                    | NodeEnum::CopyStmt(_)
                                    | NodeEnum::DeallocateStmt(_)
                                    | NodeEnum::DiscardStmt(_)
                            ) =>
                    {
                        continue;
                    }
                    Ok(Some((root, _))) => Some(root),
                    Ok(None) => continue,
                    Err(()) => None,
                };
                let mut savepoint = (&mut *tx).begin().await.expect("a savepoint");
                match sqlx::raw_sql(sql).execute(&mut *savepoint).await {
                    Ok(_) => savepoint.commit().await.expect("release the savepoint"),
                    Err(e) => {
                        savepoint
                            .rollback()
                            .await
                            .expect("roll back to the savepoint");
                        if !recorded {
                            let state = e.as_database_error().and_then(|e| e.code()).map_or_else(
                                || "CLIENT_ERROR".to_owned(),
                                |code| code.into_owned(),
                            );
                            file.statements[index].verdict = Verdict::Rejected(state);
                        }
                    }
                }
                if file.statements[index].verdict != Verdict::Accepted {
                    continue;
                }
                let Some(root) = root else {
                    continue;
                };
                if let NodeEnum::CreateFunctionStmt(create) = &root
                    && Language::of(create) == Some(Language::PlPgSql)
                {
                    created += 1;
                    pending.push((range, root));
                } else if !matches!(root, NodeEnum::CreateTrigStmt(_)) {
                    continue;
                }
                self.snapshot.triggers = Self::triggers(&mut tx).await;
                let mut still_pending = Vec::new();
                for (range, root) in pending.drain(..) {
                    let sql = &file.source[range];
                    match self.check_function(&mut tx, sql, &root).await {
                        Ok(Some(diagnostics)) => {
                            let body = AnalysableStatement::new(root, range)
                                .with_sql(sql)
                                .plpgsql_body();
                            checked.push(CheckedFunction {
                                range,
                                body,
                                diagnostics,
                            });
                        }
                        Ok(None) => still_pending.push((range, root)),
                        Err(e) => self.unchecked.push(ReportLine::new(
                            file,
                            range.start(),
                            format!("failed: {}", truncate(&e.to_string(), REPORTED_CHARS_MAX)),
                        )),
                    }
                }
                pending = still_pending;
            }
            tx.rollback().await.expect("roll back the file");
            for (range, _) in pending {
                self.unchecked.push(ReportLine::new(
                    file,
                    range.start(),
                    "not checked: a trigger function no trigger uses, or a `%TYPE` argument"
                        .to_owned(),
                ));
            }
            (created, checked)
        }

        /// Checks a function with plpgsql_check, in the transaction of its file, with every
        /// warning class but the extra security warnings, which `all_warnings` turns on too: they
        /// are the style rules that require qualified names (`requireFunctionSchema`, ...).
        async fn check_function(
            &self,
            conn: &mut PgConnection,
            sql: &str,
            root: &NodeEnum,
        ) -> Result<Option<Vec<PlPgSqlCheckDiagnostic>>, pgls_plpgsql_check::CheckError> {
            pgls_plpgsql_check::check(PlPgSqlCheckParams {
                conn,
                sql,
                ast: root,
                snapshot: &self.snapshot,
                fatal_errors: false,
                other_warnings: true,
                extra_warnings: true,
                performance_warnings: true,
                security_warnings: true,
                compatibility_warnings: true,
                without_warnings: false,
                all_warnings: false,
                use_incomment_options: true,
                incomment_options_usage_warning: false,
                constant_tracing: true,
            })
            .await
        }

        /// The triggers of the database, which tell `pgls_plpgsql_check::check` the tables to
        /// check a trigger function for.
        async fn triggers(conn: &mut PgConnection) -> Vec<Trigger> {
            let rows: Vec<(String, String, String, String, String, i16)> = sqlx::query_as(
                "select t.tgname::text, c.relname::text, n.nspname::text, p.proname::text, \
                     pn.nspname::text, t.tgtype \
                 from pg_catalog.pg_trigger t \
                 join pg_catalog.pg_class c on c.oid = t.tgrelid \
                 join pg_catalog.pg_namespace n on n.oid = c.relnamespace \
                 join pg_catalog.pg_proc p on p.oid = t.tgfoid \
                 join pg_catalog.pg_namespace pn on pn.oid = p.pronamespace \
                 where not t.tgisinternal",
            )
            .persistent(false)
            .fetch_all(conn)
            .await
            .expect("the triggers");
            rows.into_iter()
                .map(
                    |(name, table_name, table_schema, proc_name, proc_schema, tgtype)| Trigger {
                        name,
                        table_name,
                        table_schema,
                        proc_name,
                        proc_schema,
                        affected: tgtype.into(),
                        timing: tgtype.into(),
                        events: Vec::new(),
                    },
                )
                .collect()
        }

        /// Compares what plpgsql_check found in `function` with the rules' `diagnostics` of its
        /// file.
        fn add(
            &mut self,
            file: &File,
            function: &CheckedFunction,
            diagnostics: &[pgls_analyser::LinterDiagnostic],
        ) {
            let range = function.range;
            let sql = &file.source[range];
            let body = function
                .body
                .as_deref()
                .expect("a checked function has a body");
            // The rules' findings in the function, relative to it.
            let mut findings = diagnostics
                .iter()
                .filter_map(|diagnostic| {
                    let span = diagnostic.location().span?;
                    let rule = diagnostic.category()?.name().strip_prefix("lint/")?;
                    let span = span
                        .checked_sub(range.start())
                        .filter(|_| range.contains_range(span))?;
                    Some((rule, span, false))
                })
                .collect::<Vec<_>>();
            for diagnostic in &function.diagnostics {
                let description = PrintDescription(diagnostic).to_string();
                let message = description.split("\n\n").next().unwrap_or_default();
                let mut shown = truncate(message, REPORTED_CHARS_MAX);
                if message == MESSAGE_WITH_RULE_IN_HINT {
                    let hint = diagnostic.advices.hint.as_deref().unwrap_or("none");
                    shown.push_str(&format!("; hint: {}", truncate(hint, REPORTED_CHARS_MAX)));
                }
                let at = diagnostic
                    .span
                    .map_or(range.start(), |span| range.start() + span.start());
                let state = diagnostic.advices.code.as_deref().unwrap_or("-");
                let rule = diagnostic
                    .category
                    .name()
                    .strip_prefix("lint/")
                    .or_else(|| {
                        RULES_OF_SQLSTATES
                            .iter()
                            .find(|(code, _)| *code == state)
                            .map(|(_, rule)| *rule)
                    });
                let Some(rule) = rule else {
                    *self
                        .unmapped
                        .entry(format!("{state} {}", Self::message_template(message)))
                        .or_default() += 1;
                    self.extension_only.push(ReportLine::new(
                        file,
                        at,
                        format!("plpgsql_check {state}: {shown}"),
                    ));
                    continue;
                };
                let sites = diagnostic
                    .span
                    .map(|span| RuleSites::of(span, body, body.function(), range.len()));
                let rules = if message == MESSAGE_WITH_RULE_IN_HINT {
                    RULES_OF_MESSAGE_WITH_RULE_IN_HINT
                } else {
                    std::slice::from_ref(&rule)
                };
                let mut matched = None;
                for (finding_rule, finding, finding_matched) in &mut findings {
                    if rules.contains(finding_rule)
                        && sites.as_ref().is_some_and(|sites| sites.contains(*finding))
                    {
                        *finding_matched = true;
                        matched = Some(*finding_rule);
                    }
                }
                let rule = matched.unwrap_or(rule);
                let matched = matched.is_some();
                let counts = self.rules.entry(rule.to_owned()).or_default();
                if matched {
                    counts.both += 1;
                } else {
                    counts.extension_only += 1;
                    self.extension_only
                        .push(ReportLine::new(file, at, format!("{rule}: {shown}")));
                }
            }
            for (rule, finding, matched) in findings {
                let text = sql[finding]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                self.static_findings.push(StaticFinding {
                    rule: rule.to_owned(),
                    line: ReportLine::new(
                        file,
                        range.start() + finding.start(),
                        format!("{rule}: {}", truncate(&text, REPORTED_CHARS_MAX)),
                    ),
                    matched,
                });
            }
        }

        /// A message of plpgsql_check with `%s` for its quoted names and `%d` for its numbers,
        /// so that the findings of one check count together.
        fn message_template(message: &str) -> String {
            let mut template = String::with_capacity(message.len());
            let mut quoted = false;
            let mut chars = message.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '"' {
                    quoted = !quoted;
                    if quoted {
                        template.push_str("\"%s");
                    } else {
                        template.push('"');
                    }
                } else if c.is_ascii_digit() && !quoted {
                    while chars.next_if(char::is_ascii_digit).is_some() {}
                    template.push_str("%d");
                } else if !quoted {
                    template.push(c);
                }
            }
            template
        }

        /// The counts per rule, the plpgsql_check findings that no rule ports, the findings of
        /// only one side, and the functions that weren't checked.
        fn report(mut self) -> String {
            // The rules that port a check, and those that plpgsql_check's findings map to.
            let compared = self.rules.keys().cloned().collect::<BTreeSet<_>>();
            let mut static_only = Vec::new();
            for finding in self.static_findings.drain(..) {
                if finding.matched || !compared.contains(&finding.rule) {
                    continue;
                }
                if let Some(counts) = self.rules.get_mut(&finding.rule) {
                    counts.static_only += 1;
                }
                static_only.push(finding.line);
            }
            let mut report =
                String::from("Rule (plpgsql_check checks): both, extension only, static only\n");
            for (rule, counts) in &self.rules {
                let ids = self
                    .ported
                    .0
                    .get(rule.as_str())
                    .into_iter()
                    .flatten()
                    .copied()
                    .map(str::to_owned)
                    .chain(
                        RULES_OF_SQLSTATES
                            .iter()
                            .filter(|(_, of)| of == rule)
                            .map(|(code, _)| format!("SQLSTATE {code}")),
                    )
                    .collect::<Vec<_>>();
                let ids = if ids.is_empty() {
                    "no port".to_owned()
                } else {
                    ids.join(", ")
                };
                report.push_str(&format!(
                    "{rule} ({ids}): {}, {}, {}\n",
                    counts.both, counts.extension_only, counts.static_only
                ));
            }
            report
                .push_str("\nplpgsql_check findings that no rule ports, by SQLSTATE and message\n");
            for (message, count) in &self.unmapped {
                report.push_str(&format!("{count:>5} {message}\n"));
            }
            for (title, lines) in [
                ("Extension only", &mut self.extension_only),
                ("Static only", &mut static_only),
                ("Not checked", &mut self.unchecked),
            ] {
                lines.sort();
                report.push_str(&format!("\n{title}\n"));
                for line in lines.iter() {
                    report.push_str(&format!("{line}\n"));
                }
            }
            report
        }
    }
}

/// Compares the output columns that the resolver infers with the types that Postgres described
/// for each accepted statement that returns rows ([`pgls_postgres_regress::Statement::output_types`]),
/// on every version, against the catalog of a fresh database on that version.
///
/// Each file is walked like lint walks it, over the statements Postgres accepted, so that each
/// statement sees what the statements that ran before it created. A column whose type the
/// resolver doesn't know is fine. A known type that
/// differs, or a different number of columns, is a mismatch. The mismatches are snapshotted per
/// version, so a new one fails the test and a fixed one shows up as a diff.
#[test]
fn output_types_agree_with_postgres() {
    for version in pgls_postgres_regress::versions() {
        let catalog = catalog(&version);
        let files = version.files();
        let compared = files
            .par_iter()
            .map(|file| OutputTypes::compare(&catalog, file))
            .collect::<Vec<_>>();
        let mut total = OutputTypes::default();
        for file in compared {
            total.add(file);
        }
        insta::assert_snapshot!(
            format!("output_types_{}", version.major),
            total.report(&version)
        );
    }
}

#[derive(Default)]
struct OutputTypes {
    /// The statements with recorded output types.
    statements: usize,
    /// The statements whose output columns the resolver doesn't know.
    unresolved: usize,
    /// The columns of the other statements whose type the resolver knows, and that have the
    /// type Postgres described.
    agree: usize,
    /// The columns of the other statements whose type the resolver doesn't know.
    unknown: usize,
    /// One entry per statement whose columns differ from what Postgres described.
    mismatches: Vec<String>,
}

impl OutputTypes {
    fn compare(catalog: &Arc<CatalogBase>, file: &File) -> Self {
        let mut compared = OutputTypes::default();
        Statements::accepted(file).walk(catalog, |stmt, file_context| {
            if stmt.function.is_some() || stmt.has_identifier_parameters {
                return;
            }
            let Some((statement, recorded)) = file
                .statements
                .binary_search_by_key(&stmt.range.start(), |x| x.range.start())
                .ok()
                .and_then(|index| file.statements.get(index))
                .and_then(|x| Some((x, x.output_types.as_ref()?)))
            else {
                return;
            };
            compared.statements += 1;
            let Some(columns) = file_context
                .resolution(stmt)
                .output
                .as_ref()
                .and_then(|output| output.columns())
            else {
                compared.unresolved += 1;
                return;
            };
            let inferred = columns
                .iter()
                .map(|column| {
                    let ty = column.ty.as_ref()?;
                    Self::type_name(file_context.catalog(), ty)
                })
                .collect::<Vec<_>>();
            let differs = inferred.len() != recorded.len()
                || inferred
                    .iter()
                    .zip(recorded)
                    .any(|(inferred, recorded)| inferred.as_ref().is_some_and(|x| x != recorded));
            if differs {
                let (line, col) = file.line_col(statement);
                let inferred = inferred
                    .iter()
                    .map(|x| x.as_deref().unwrap_or("?"))
                    .collect::<Vec<_>>();
                compared.mismatches.push(format!(
                    "{}.sql:{line}:{col}: inferred {}, Postgres {}\n  {}",
                    file.name,
                    inferred.join(", "),
                    recorded.join(", "),
                    truncate(&file.sql(statement).replace('\n', " "), 200)
                ));
            } else {
                compared.unknown += inferred.iter().filter(|x| x.is_none()).count();
                compared.agree += inferred.iter().filter(|x| x.is_some()).count();
            }
        });
        compared
    }

    /// The type that Postgres describes a column of type `ty` by, as `schema.name`, if it is
    /// known.
    fn type_name(catalog: &Catalog, ty: &Type) -> Option<String> {
        let id = match ty {
            // An unknown literal in a select list or RETURNING list becomes `text`
            // ([`resolveTargetListUnknowns`]).
            //
            // [`resolveTargetListUnknowns`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_target.c#L288
            Type::UnknownLiteral => return Some("pg_catalog.text".to_owned()),
            Type::Record(_) => return Some("pg_catalog.record".to_owned()),
            Type::Named(id) => id,
        };
        // A column of a domain is described by the domain's base type
        // ([`SendRowDescriptionMessage`]).
        //
        // [`SendRowDescriptionMessage`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/common/printtup.c#L166
        let Decision::Known(base) = pgls_catalog::base_type(catalog, id) else {
            return None;
        };
        CatalogObjects::type_name(catalog, &Type::Named(base))
    }

    fn add(&mut self, other: OutputTypes) {
        self.statements += other.statements;
        self.unresolved += other.unresolved;
        self.agree += other.agree;
        self.unknown += other.unknown;
        self.mismatches.extend(other.mismatches);
    }

    fn report(&self, version: &Version) -> String {
        let mut report = format!(
            "{}: {} statements that return rows, {} without inferred output columns. Of the \
             columns of the others, {} have the type Postgres described, {} an unknown type. {} \
             statements differ\n",
            version.tag,
            self.statements,
            self.unresolved,
            self.agree,
            self.unknown,
            self.mismatches.len()
        );
        for mismatch in &self.mismatches {
            report.push('\n');
            report.push_str(mismatch);
            report.push('\n');
        }
        report
    }
}

/// Rewrites each output column of the accepted `SELECT`s, and of the RETURNING lists of the
/// accepted INSERT, UPDATE, DELETE and MERGE statements, whose type the resolver infers, in ways
/// that keep its type in Postgres, and checks that the resolver keeps it too, with no new finding:
///
/// - `coalesce(e)`: the common type of one input is its type, and `text` for an unknown literal
///   ([`select_common_type`]);
/// - `case when true then e end`: the same, except that a domain becomes its base type, as the
///   implicit `else null` is one more input ([`transformCaseExpr`]);
/// - `e::T`, with `T` the inferred type, unless it is a pseudo-type.
///
/// `(e)` is the same tree as `e`. The rewritten column keeps its name, which `ORDER BY` and
/// `GROUP BY` may refer to. A `*` is as many columns as it expands to.
///
/// Then every expression below the select list or RETURNING list entries, in the other clauses,
/// in subqueries, FROM items and CTEs is wrapped in `coalesce(..)` at once
/// ([`Rewrite::coalesce_subexpressions`]): each output column must keep its type, with no finding
/// more. This applies to the statements without RETURNING too.
///
/// [`select_common_type`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L1345
/// [`transformCaseExpr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1739
#[test]
fn inferred_types_survive_rewrites() {
    let mut failures = Vec::new();
    for version in pgls_postgres_regress::versions() {
        let catalog = catalog(&version);
        let files = version.files();
        failures.par_extend(
            files
                .par_iter()
                .flat_map_iter(|file| Rewrite::check(&catalog, file)),
        );
    }
    assert!(
        failures.is_empty(),
        "{} rewrites changed or lost the inferred type, or added a finding:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// The rewrites of [`inferred_types_survive_rewrites`].
#[derive(Clone, Copy, Debug)]
enum Rewrite {
    Coalesce,
    Case,
    Cast,
}

impl Rewrite {
    const ALL: [Rewrite; 3] = [Rewrite::Coalesce, Rewrite::Case, Rewrite::Cast];

    /// `expr` rewritten, and the type Postgres gives it, if this rewrite applies to `ty`.
    fn apply(self, catalog: &Catalog, expr: &Node, ty: &Type) -> Option<(Node, Type)> {
        let boxed = Some(Box::new(expr.clone()));
        let node = |node| Node { node: Some(node) };
        let common = match ty {
            Type::UnknownLiteral => catalog.builtin_type("text").map(Type::Named)?,
            Type::Named(id) if matches!(self, Rewrite::Case) => {
                match pgls_catalog::base_type(catalog, id) {
                    Decision::Known(base) => Type::Named(base),
                    Decision::Unknown => return None,
                }
            }
            Type::Named(_) => ty.clone(),
            Type::Record(_) => return None,
        };
        let rewritten = match self {
            Rewrite::Coalesce => NodeEnum::CoalesceExpr(Box::new(protobuf::CoalesceExpr {
                args: vec![expr.clone()],
                location: -1,
                ..Default::default()
            })),
            Rewrite::Case => {
                let when = protobuf::CaseWhen {
                    expr: Some(Box::new(node(NodeEnum::AConst(protobuf::AConst {
                        isnull: false,
                        location: -1,
                        val: Some(protobuf::a_const::Val::Boolval(protobuf::Boolean {
                            boolval: true,
                        })),
                    })))),
                    result: boxed,
                    location: -1,
                    ..Default::default()
                };
                NodeEnum::CaseExpr(Box::new(protobuf::CaseExpr {
                    args: vec![node(NodeEnum::CaseWhen(Box::new(when)))],
                    location: -1,
                    ..Default::default()
                }))
            }
            Rewrite::Cast => {
                let Type::Named(id) = ty else { return None };
                let info = catalog.type_by_id(id).found()?;
                if info.kind == Some(TypeKind::Pseudo) {
                    return None;
                }
                let names = [info.schema, info.name]
                    .into_iter()
                    .map(|sval| node(NodeEnum::String(protobuf::String { sval })))
                    .collect();
                NodeEnum::TypeCast(Box::new(protobuf::TypeCast {
                    arg: boxed,
                    type_name: Some(protobuf::TypeName {
                        names,
                        typemod: -1,
                        location: -1,
                        ..Default::default()
                    }),
                    location: -1,
                }))
            }
        };
        Some((node(rewritten), common))
    }

    /// The rewrites of the accepted `SELECT`, INSERT, UPDATE, DELETE and MERGE statements of
    /// `file` that change the inferred type or add a finding.
    fn check(catalog: &Arc<CatalogBase>, file: &File) -> Vec<String> {
        let mut failures = Vec::new();
        Statements::accepted(file).walk(catalog, |stmt, file_context| {
            if stmt.function.is_some() || stmt.has_identifier_parameters {
                return;
            }
            let Some(target_list) = Self::target_list(&stmt.root) else {
                return;
            };
            let resolution = file_context.resolution(stmt);
            let output = resolution.output.as_ref();
            let columns = output.and_then(|output| output.columns());
            let catalog = file_context.catalog();
            let resolve = |root: &NodeEnum| {
                pgls_resolve::resolve(pgls_resolve::ResolveParams {
                    stmt: root,
                    catalog,
                    search_path: file_context.session().search_path(),
                    function: None,
                    sql: None,
                    collect_references: false,
                    collect_lookups: false,
                })
            };
            let mut fail = |what: String, after: &pgls_resolve::Resolution| {
                let statement = file
                    .statements
                    .binary_search_by_key(&stmt.range.start(), |x| x.range.start())
                    .ok()
                    .and_then(|index| file.statements.get(index))
                    .expect("an accepted statement is in the file");
                let (line, col) = file.line_col(statement);
                let findings = after
                    .findings
                    .iter()
                    .map(|x| format!("{:?}", x.kind))
                    .collect::<Vec<_>>();
                failures.push(format!(
                    "{}.sql:{line}:{col}: {what}, findings {findings:?}\n  {}",
                    file.name,
                    truncate(&file.sql(statement).replace('\n', " "), 200)
                ));
            };

            // The select list entries that are one column, with their output position. A `*`
            // is as many columns as it expands to.
            let mut position = 0;
            let mut entries = Vec::new();
            let targets = output
                .filter(|_| columns.is_some())
                .map_or(&[][..], |x| &x.targets);
            for (index, target) in targets.iter().enumerate() {
                let width = target.columns.as_ref().map_or(0, Vec::len);
                if let (None, Some([column])) = (&target.star, target.columns.as_deref())
                    && let Some(Node {
                        node: Some(NodeEnum::ResTarget(entry)),
                    }) = target_list.get(index)
                    && let Some(value) = entry.val.as_deref()
                {
                    entries.push((index, position, value, column));
                }
                position += width;
            }
            for (index, position, value, column) in entries {
                let Some(ty) = &column.ty else { continue };
                for rewrite in Rewrite::ALL {
                    let Some((rewritten, expected)) = rewrite.apply(catalog, value, ty) else {
                        continue;
                    };
                    let mut root = (*stmt.root).clone();
                    if let Some(NodeEnum::ResTarget(target)) = Self::target_list_mut(&mut root)
                        .and_then(|list| list.get_mut(index))
                        .and_then(|x| x.node.as_mut())
                    {
                        target.val = Some(Box::new(rewritten));
                        target.name.clone_from(&column.name);
                    }
                    let after = resolve(&root);
                    let inferred = after
                        .output
                        .as_ref()
                        .and_then(|x| x.columns())
                        .and_then(|columns| columns.into_iter().nth(position)?.ty);
                    if inferred.as_ref() != Some(&expected)
                        || after.findings.len() > resolution.findings.len()
                    {
                        fail(
                            format!(
                                "{rewrite:?} of column {position}: {expected:?} became {inferred:?}"
                            ),
                            &after,
                        );
                    }
                }
            }

            // Every subexpression at once in `coalesce(..)`.
            let mut root = (*stmt.root).clone();
            if Self::coalesce_subexpressions(&mut root) == 0 {
                return;
            }
            // The output names come from the left-most select, and `ORDER BY` may refer to them.
            if let NodeEnum::SelectStmt(rewritten) = &mut root
                && let Some(output) = output
            {
                let mut leftmost = &mut **rewritten;
                while leftmost.larg.is_some() {
                    let Some(larg) = leftmost.larg.as_deref_mut() else {
                        break;
                    };
                    leftmost = larg;
                }
                for (entry, target) in leftmost.target_list.iter_mut().zip(&output.targets) {
                    if let (Some(NodeEnum::ResTarget(entry)), None, Some([column])) =
                        (entry.node.as_mut(), &target.star, target.columns.as_deref())
                    {
                        entry.name.clone_from(&column.name);
                    }
                }
            }
            let after = resolve(&root);
            let inferred = after.output.as_ref().and_then(|x| x.columns());
            let changed = columns
                .iter()
                .flatten()
                .enumerate()
                .find(|(position, column)| {
                    column.ty.is_some()
                        && inferred
                            .as_ref()
                            .and_then(|inferred| inferred.get(*position))
                            .map(|x| &x.ty)
                            != Some(&column.ty)
                });
            if let Some((position, column)) = changed {
                let inferred = inferred
                    .as_ref()
                    .and_then(|inferred| inferred.get(position)?.ty.clone());
                fail(
                    format!(
                        "subexpressions in coalesce: column {position}: {:?} became {inferred:?}",
                        column.ty
                    ),
                    &after,
                );
            } else if after.findings.len() > resolution.findings.len() {
                fail("subexpressions in coalesce".to_owned(), &after);
            }
        });
        failures
    }

    /// The select list of a `SELECT`, or the RETURNING list of INSERT, UPDATE, DELETE or MERGE:
    /// the entries of the statement's output. `None` for other statements.
    fn target_list(root: &NodeEnum) -> Option<&[Node]> {
        let returning = match root {
            NodeEnum::SelectStmt(select) => return Some(&select.target_list),
            NodeEnum::InsertStmt(insert) => &insert.returning_clause,
            NodeEnum::UpdateStmt(update) => &update.returning_clause,
            NodeEnum::DeleteStmt(delete) => &delete.returning_clause,
            NodeEnum::MergeStmt(merge) => &merge.returning_clause,
            _ => return None,
        };
        Some(returning.as_ref().map_or(&[], |clause| &clause.exprs))
    }

    /// The entries of [`Rewrite::target_list`], to rewrite them.
    fn target_list_mut(root: &mut NodeEnum) -> Option<&mut Vec<Node>> {
        match root {
            NodeEnum::SelectStmt(select) => Some(&mut select.target_list),
            NodeEnum::InsertStmt(insert) => Some(&mut insert.returning_clause.as_mut()?.exprs),
            NodeEnum::UpdateStmt(update) => Some(&mut update.returning_clause.as_mut()?.exprs),
            NodeEnum::DeleteStmt(delete) => Some(&mut delete.returning_clause.as_mut()?.exprs),
            NodeEnum::MergeStmt(merge) => Some(&mut merge.returning_clause.as_mut()?.exprs),
            _ => None,
        }
    }

    /// Wraps every expression of a `SELECT`, INSERT, UPDATE, DELETE or MERGE in `coalesce(..)`,
    /// below its select list or RETURNING list entries and in its other clauses, subqueries,
    /// FROM items and CTEs, and returns how many. `coalesce(e)` has the type of `e`, domains
    /// included ([`select_common_type`]), unless `e` is an unknown literal, so constants and
    /// parameters stay as they are, and so does a bare name in `ORDER BY`, `GROUP BY` and
    /// `DISTINCT ON`, which may refer to an output column. Rows stay too, since a comparison of
    /// two rows compares their fields, and so does the index predicate of `ON CONFLICT`, which
    /// must match the predicate of an index as written ([`infer_arbiter_indexes`]). A value
    /// assigned to a column keeps its type, so it is coerced the same way.
    ///
    /// The columns of a subquery in FROM or of a CTE are named after their entries
    /// ([`FigureColname`]), and that name can come from a part of the entry: from the argument
    /// of a cast, a `COLLATE`, a subscript, from the `ELSE` of a CASE or from the select list of
    /// a subquery. Those entries stay as they are, unless they are named with `AS`.
    ///
    /// [`select_common_type`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L1345
    /// [`infer_arbiter_indexes`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/optimizer/util/plancat.c#L713
    /// [`FigureColname`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_target.c#L1752
    fn coalesce_subexpressions(root: &mut NodeEnum) -> usize {
        let mut wrapped = 0;
        let mut stack = Vec::new();
        Slot::push_statement(root, &mut stack);
        while let Some(slot) = stack.pop() {
            match slot {
                Slot::Select(select) => Slot::push_select(select, false, &mut stack),
                Slot::Subquery(select) => Slot::push_select(select, true, &mut stack),
                Slot::From(node) => match node.node.as_mut() {
                    Some(NodeEnum::JoinExpr(join)) => {
                        stack.extend(join.quals.as_deref_mut().map(Slot::Expr));
                        stack.extend(join.larg.as_deref_mut().map(Slot::From));
                        stack.extend(join.rarg.as_deref_mut().map(Slot::From));
                    }
                    Some(NodeEnum::RangeSubselect(subselect)) => {
                        if let Some(NodeEnum::SelectStmt(select)) = subselect
                            .subquery
                            .as_deref_mut()
                            .and_then(|x| x.node.as_mut())
                        {
                            stack.push(Slot::Subquery(select));
                        }
                    }
                    // The function of each entry is `[call, column definitions]`.
                    Some(NodeEnum::RangeFunction(function)) => {
                        for entry in &mut function.functions {
                            if let Some(NodeEnum::List(entry)) = entry.node.as_mut()
                                && let Some(call) = entry.items.first_mut()
                                && matches!(call.node, Some(NodeEnum::FuncCall(_)))
                            {
                                stack.push(Slot::Children(call));
                            }
                        }
                    }
                    _ => {}
                },
                Slot::Item(node) => match &node.node {
                    Some(NodeEnum::GroupingSet(_)) => {
                        if let Some(NodeEnum::GroupingSet(set)) = node.node.as_mut() {
                            stack.extend(set.content.iter_mut().map(Slot::Item));
                        }
                    }
                    Some(NodeEnum::ColumnRef(column)) if column.fields.len() == 1 => {}
                    _ => stack.push(Slot::Expr(node)),
                },
                Slot::Children(node) => Slot::push_children(node, &mut stack),
                Slot::Expr(node) if Slot::wraps(node) => {
                    wrapped += 1;
                    let inner = std::mem::take(node);
                    node.node = Some(NodeEnum::CoalesceExpr(Box::new(protobuf::CoalesceExpr {
                        args: vec![inner],
                        location: -1,
                        ..Default::default()
                    })));
                    if let Some(NodeEnum::CoalesceExpr(coalesce)) = node.node.as_mut()
                        && let Some(inner) = coalesce.args.first_mut()
                    {
                        Slot::push_children(inner, &mut stack);
                    }
                }
                Slot::Expr(node) => Slot::push_children(node, &mut stack),
            }
        }
        wrapped
    }
}

/// A part of a statement that [`Rewrite::coalesce_subexpressions`] visits.
enum Slot<'a> {
    /// A query whose output names don't matter.
    Select(&'a mut protobuf::SelectStmt),
    /// A subquery in FROM or a CTE, whose output names do.
    Subquery(&'a mut protobuf::SelectStmt),
    /// An entry of FROM: the conditions of its joins, its subqueries and the arguments of its
    /// functions.
    From(&'a mut Node),
    /// An entry of `ORDER BY`, `GROUP BY` or `DISTINCT ON`.
    Item(&'a mut Node),
    /// An expression whose children are visited, but that stays itself.
    Children(&'a mut Node),
    Expr(&'a mut Node),
}

impl<'a> Slot<'a> {
    /// Whether an expression is wrapped: not a constant, parameter, row, `*` or anything that
    /// isn't an expression.
    fn wraps(node: &Node) -> bool {
        match &node.node {
            Some(NodeEnum::ColumnRef(_) | NodeEnum::AIndirection(_)) => {
                node.node.as_ref().is_some_and(|x| !x.is_star())
            }
            Some(
                NodeEnum::FuncCall(_)
                | NodeEnum::AExpr(_)
                | NodeEnum::TypeCast(_)
                | NodeEnum::CaseExpr(_)
                | NodeEnum::CoalesceExpr(_)
                | NodeEnum::MinMaxExpr(_)
                | NodeEnum::BoolExpr(_)
                | NodeEnum::NullTest(_)
                | NodeEnum::BooleanTest(_)
                | NodeEnum::SubLink(_)
                | NodeEnum::AArrayExpr(_)
                | NodeEnum::SqlvalueFunction(_),
            ) => true,
            _ => false,
        }
    }

    /// The clauses of a statement.
    fn push_statement(root: &'a mut NodeEnum, stack: &mut Vec<Slot<'a>>) {
        let entries = |list: &'a mut Vec<Node>| list.iter_mut().map(Slot::Children);
        let returning = |clause: Option<&'a mut protobuf::ReturningClause>| {
            clause
                .into_iter()
                .flat_map(|clause| entries(&mut clause.exprs))
        };
        match root {
            NodeEnum::SelectStmt(select) => stack.push(Slot::Select(select)),
            NodeEnum::InsertStmt(insert) => {
                Self::push_with(insert.with_clause.as_mut(), stack);
                if let Some(NodeEnum::SelectStmt(select)) = insert
                    .select_stmt
                    .as_deref_mut()
                    .and_then(|x| x.node.as_mut())
                {
                    stack.push(Slot::Select(select));
                }
                if let Some(on_conflict) = insert.on_conflict_clause.as_deref_mut() {
                    Self::push_assignments(&mut on_conflict.target_list, stack);
                    stack.extend(on_conflict.where_clause.as_deref_mut().map(Slot::Expr));
                }
                stack.extend(returning(insert.returning_clause.as_mut()));
            }
            NodeEnum::UpdateStmt(update) => {
                Self::push_with(update.with_clause.as_mut(), stack);
                Self::push_assignments(&mut update.target_list, stack);
                stack.extend(update.from_clause.iter_mut().map(Slot::From));
                stack.extend(update.where_clause.as_deref_mut().map(Slot::Expr));
                stack.extend(returning(update.returning_clause.as_mut()));
            }
            NodeEnum::DeleteStmt(delete) => {
                Self::push_with(delete.with_clause.as_mut(), stack);
                stack.extend(delete.using_clause.iter_mut().map(Slot::From));
                stack.extend(delete.where_clause.as_deref_mut().map(Slot::Expr));
                stack.extend(returning(delete.returning_clause.as_mut()));
            }
            NodeEnum::MergeStmt(merge) => {
                Self::push_with(merge.with_clause.as_mut(), stack);
                stack.extend(merge.source_relation.as_deref_mut().map(Slot::From));
                stack.extend(merge.join_condition.as_deref_mut().map(Slot::Expr));
                for when in &mut merge.merge_when_clauses {
                    if let Some(NodeEnum::MergeWhenClause(when)) = when.node.as_mut() {
                        stack.extend(when.condition.as_deref_mut().map(Slot::Expr));
                        Self::push_assignments(&mut when.target_list, stack);
                        stack.extend(when.values.iter_mut().map(Slot::Expr));
                    }
                }
                stack.extend(returning(merge.returning_clause.as_mut()));
            }
            _ => {}
        }
    }

    /// The values of `SET a = ..` and `SET (a, b) = ..`.
    fn push_assignments(targets: &'a mut [Node], stack: &mut Vec<Slot<'a>>) {
        for target in targets {
            if let Some(NodeEnum::ResTarget(target)) = target.node.as_mut() {
                stack.extend(target.val.as_deref_mut().map(Slot::Expr));
            }
        }
    }

    fn push_with(with: Option<&'a mut protobuf::WithClause>, stack: &mut Vec<Slot<'a>>) {
        for cte in with.into_iter().flat_map(|with| &mut with.ctes) {
            if let Some(NodeEnum::CommonTableExpr(cte)) = cte.node.as_mut()
                && let Some(NodeEnum::SelectStmt(select)) =
                    cte.ctequery.as_deref_mut().and_then(|x| x.node.as_mut())
            {
                stack.push(Slot::Subquery(select));
            }
        }
    }

    /// The clauses of a query. With `named`, the entries named after a part of them stay as
    /// they are (see [`Rewrite::coalesce_subexpressions`]).
    fn push_select(select: &'a mut protobuf::SelectStmt, named: bool, stack: &mut Vec<Slot<'a>>) {
        for target in &mut select.target_list {
            if let Some(NodeEnum::ResTarget(target)) = target.node.as_mut() {
                let named_after_a_part = target.name.is_empty()
                    && matches!(
                        target.val.as_deref().and_then(|x| x.node.as_ref()),
                        Some(
                            NodeEnum::TypeCast(_)
                                | NodeEnum::CollateClause(_)
                                | NodeEnum::AIndirection(_)
                                | NodeEnum::CaseExpr(_)
                                | NodeEnum::SubLink(_)
                        )
                    );
                if named && named_after_a_part {
                    continue;
                }
                stack.extend(target.val.as_deref_mut().map(Slot::Children));
            }
        }
        Self::push_with(select.with_clause.as_mut(), stack);
        stack.extend(select.from_clause.iter_mut().map(Slot::From));
        stack.extend(select.where_clause.as_deref_mut().map(Slot::Expr));
        stack.extend(select.group_clause.iter_mut().map(Slot::Item));
        stack.extend(select.having_clause.as_deref_mut().map(Slot::Expr));
        stack.extend(select.distinct_clause.iter_mut().map(Slot::Item));
        for sort in &mut select.sort_clause {
            if let Some(NodeEnum::SortBy(sort)) = sort.node.as_mut() {
                stack.extend(sort.node.as_deref_mut().map(Slot::Item));
            }
        }
        for window in &mut select.window_clause {
            if let Some(NodeEnum::WindowDef(window)) = window.node.as_mut() {
                Self::push_window(window, stack);
            }
        }
        stack.extend(select.values_lists.iter_mut().map(Slot::Children));
        stack.extend(select.limit_count.as_deref_mut().map(Slot::Expr));
        stack.extend(select.limit_offset.as_deref_mut().map(Slot::Expr));
        let query = if named { Slot::Subquery } else { Slot::Select };
        stack.extend(select.larg.as_deref_mut().map(query));
        stack.extend(select.rarg.as_deref_mut().map(query));
    }

    fn push_window(window: &'a mut protobuf::WindowDef, stack: &mut Vec<Slot<'a>>) {
        stack.extend(window.partition_clause.iter_mut().map(Slot::Expr));
        stack.extend(window.order_clause.iter_mut().map(Slot::Expr));
    }

    fn push_children(node: &'a mut Node, stack: &mut Vec<Slot<'a>>) {
        let exprs = |nodes: &'a mut Vec<Node>| nodes.iter_mut().map(Slot::Expr);
        match node.node.as_mut() {
            Some(NodeEnum::List(list)) => stack.extend(exprs(&mut list.items)),
            Some(NodeEnum::AExpr(expr)) => {
                stack.extend(expr.lexpr.as_deref_mut().map(Slot::Expr));
                stack.extend(expr.rexpr.as_deref_mut().map(Slot::Expr));
            }
            Some(NodeEnum::BoolExpr(expr)) => stack.extend(exprs(&mut expr.args)),
            Some(NodeEnum::FuncCall(call)) => {
                for arg in &mut call.args {
                    if matches!(arg.node, Some(NodeEnum::NamedArgExpr(_))) {
                        if let Some(NodeEnum::NamedArgExpr(named)) = arg.node.as_mut() {
                            stack.extend(named.arg.as_deref_mut().map(Slot::Expr));
                        }
                    } else {
                        stack.push(Slot::Expr(arg));
                    }
                }
                stack.extend(exprs(&mut call.agg_order));
                stack.extend(call.agg_filter.as_deref_mut().map(Slot::Expr));
                if let Some(window) = call.over.as_deref_mut() {
                    Self::push_window(window, stack);
                }
            }
            Some(NodeEnum::SortBy(sort)) => stack.extend(sort.node.as_deref_mut().map(Slot::Expr)),
            Some(NodeEnum::TypeCast(cast)) => stack.extend(cast.arg.as_deref_mut().map(Slot::Expr)),
            Some(NodeEnum::CollateClause(collate)) => {
                stack.extend(collate.arg.as_deref_mut().map(Slot::Expr));
            }
            Some(NodeEnum::CaseExpr(case)) => {
                stack.extend(case.arg.as_deref_mut().map(Slot::Expr));
                stack.extend(exprs(&mut case.args));
                stack.extend(case.defresult.as_deref_mut().map(Slot::Expr));
            }
            Some(NodeEnum::CaseWhen(when)) => {
                stack.extend(when.expr.as_deref_mut().map(Slot::Expr));
                stack.extend(when.result.as_deref_mut().map(Slot::Expr));
            }
            Some(NodeEnum::CoalesceExpr(coalesce)) => stack.extend(exprs(&mut coalesce.args)),
            Some(NodeEnum::MinMaxExpr(minmax)) => stack.extend(exprs(&mut minmax.args)),
            Some(NodeEnum::NullTest(test)) => stack.extend(test.arg.as_deref_mut().map(Slot::Expr)),
            Some(NodeEnum::BooleanTest(test)) => {
                stack.extend(test.arg.as_deref_mut().map(Slot::Expr));
            }
            Some(NodeEnum::SubLink(link)) => {
                stack.extend(link.testexpr.as_deref_mut().map(Slot::Expr));
                if let Some(NodeEnum::SelectStmt(select)) =
                    link.subselect.as_deref_mut().and_then(|x| x.node.as_mut())
                {
                    stack.push(Slot::Select(select));
                }
            }
            Some(NodeEnum::AIndirection(indirection)) => {
                stack.extend(indirection.arg.as_deref_mut().map(Slot::Expr));
                for index in &mut indirection.indirection {
                    if let Some(NodeEnum::AIndices(indices)) = index.node.as_mut() {
                        stack.extend(indices.lidx.as_deref_mut().map(Slot::Expr));
                        stack.extend(indices.uidx.as_deref_mut().map(Slot::Expr));
                    }
                }
            }
            Some(NodeEnum::AArrayExpr(array)) => stack.extend(exprs(&mut array.elements)),
            Some(NodeEnum::RowExpr(row)) => stack.extend(exprs(&mut row.args)),
            // `SET (a, b) = (select ..)` or `SET (a, b) = (x, y)`: the row stays.
            Some(NodeEnum::MultiAssignRef(assign)) => {
                stack.extend(assign.source.as_deref_mut().map(Slot::Children));
            }
            _ => {}
        }
    }
}

/// Compares the catalog after each file with the objects of the database after Postgres ran it
/// ([`pgls_postgres_regress::File::objects`]), on every version, from the catalog of a fresh
/// database on that version.
///
/// The file is walked over the statements Postgres accepted, like the database ran them. Each
/// object of the database is looked up in the catalog:
/// - One that the catalog knows to be missing, or whose kind, columns, column types or number of
///   overloads differ, is a mismatch.
/// - One the catalog can't tell about is fine, and so is a column whose type it doesn't know, or
///   a relation whose columns it doesn't know.
///
/// A schema, relation, type or function name that the catalog has and the database doesn't is a
/// mismatch too. Temporary objects are left out: the session that created them ended. The
/// mismatches are snapshotted per version, so a new one fails the test and a fixed one shows up
/// as a diff.
#[test]
fn catalog_agrees_with_postgres() {
    for version in pgls_postgres_regress::versions() {
        let catalog = catalog(&version);
        let files = version.files();
        let compared = files
            .par_iter()
            .map(|file| CatalogObjects::compare(&catalog, file))
            .collect::<Vec<_>>();
        let mut total = CatalogObjects::default();
        for file in compared {
            total.add(file);
        }
        insta::assert_snapshot!(format!("catalog_{}", version.major), total.report(&version));
    }
}

#[derive(Default)]
struct CatalogObjects {
    /// The objects of the databases after the files.
    objects: usize,
    /// The objects that the catalog has like the database.
    agree: usize,
    /// The objects that the catalog can't tell about, or only in part.
    unknown: usize,
    /// One entry per object that differs, is missing or is extra.
    mismatches: Vec<String>,
}

/// How an object of the database compares with the catalog.
enum Comparison {
    Agrees,
    Unknown,
    Differs(String),
}

impl CatalogObjects {
    fn compare(catalog: &Arc<CatalogBase>, file: &File) -> Self {
        let walk = Statements::accepted(file).walk(catalog, |_, _| {});
        let catalog = &walk.catalog;
        let mut compared = CatalogObjects::default();
        for object in &file.objects {
            compared.objects += 1;
            match Self::compare_object(catalog, object) {
                Comparison::Agrees => compared.agree += 1,
                Comparison::Unknown => compared.unknown += 1,
                Comparison::Differs(difference) => compared
                    .mismatches
                    .push(format!("{}.sql: {difference}", file.name)),
            }
        }
        for extra in Self::extra(catalog, &file.objects) {
            compared
                .mismatches
                .push(format!("{}.sql: {extra} isn't in the database", file.name));
        }
        compared
    }

    fn compare_object(catalog: &Catalog, object: &DatabaseObject) -> Comparison {
        match object {
            DatabaseObject::Schema { name } => match catalog.schema(name) {
                Lookup::Found(()) => Comparison::Agrees,
                Lookup::Unknown => Comparison::Unknown,
                Lookup::Missing => Comparison::Differs(format!("schema {name} is missing")),
            },
            DatabaseObject::Relation {
                kind,
                schema,
                name,
                columns,
            } => {
                let relation = match catalog.relation(Some(schema), name, &[]) {
                    Lookup::Found(relation) => relation,
                    Lookup::Unknown => return Comparison::Unknown,
                    Lookup::Missing => {
                        return Comparison::Differs(format!("relation {schema}.{name} is missing"));
                    }
                };
                let expected = match kind {
                    'r' => RelationKind::Table,
                    'p' => RelationKind::PartitionedTable,
                    'v' => RelationKind::View,
                    'm' => RelationKind::MaterializedView,
                    'f' => RelationKind::ForeignTable,
                    _ => RelationKind::Other,
                };
                if relation.kind != expected {
                    return Comparison::Differs(format!(
                        "relation {schema}.{name} is a {:?}, not a {expected:?}",
                        relation.kind
                    ));
                }
                let Some(inferred) = &relation.columns else {
                    return Comparison::Unknown;
                };
                let inferred = inferred
                    .iter()
                    .map(|column| {
                        let ty = column
                            .ty
                            .as_ref()
                            .and_then(|ty| Self::type_name(catalog, ty));
                        (column.name.as_str(), ty)
                    })
                    .collect::<Vec<_>>();
                let differs = inferred.len() != columns.len()
                    || inferred.iter().zip(columns).any(|((name, ty), column)| {
                        *name != column.0 || ty.as_ref().is_some_and(|ty| *ty != column.1)
                    });
                if differs {
                    let inferred = inferred
                        .iter()
                        .map(|(name, ty)| format!("{name} {}", ty.as_deref().unwrap_or("?")))
                        .collect::<Vec<_>>();
                    let columns = columns
                        .iter()
                        .map(|(name, ty)| format!("{name} {ty}"))
                        .collect::<Vec<_>>();
                    Comparison::Differs(format!(
                        "relation {schema}.{name} has the columns ({}), not ({})",
                        inferred.join(", "),
                        columns.join(", ")
                    ))
                } else if inferred.iter().any(|(_, ty)| ty.is_none()) {
                    Comparison::Unknown
                } else {
                    Comparison::Agrees
                }
            }
            DatabaseObject::Type { kind, schema, name } => {
                match catalog.type_(Some(schema), name, &[]) {
                    Lookup::Found(info) => match info.kind {
                        None => Comparison::Unknown,
                        Some(inferred) if inferred.code() == kind.to_string() => Comparison::Agrees,
                        Some(inferred) => Comparison::Differs(format!(
                            "type {schema}.{name} is a {inferred:?}, not of kind {kind}"
                        )),
                    },
                    Lookup::Unknown => Comparison::Unknown,
                    Lookup::Missing => {
                        Comparison::Differs(format!("type {schema}.{name} is missing"))
                    }
                }
            }
            DatabaseObject::Function {
                kind,
                schema,
                name,
                overloads,
            } => {
                let functions = match catalog.functions(Some(schema), name, &[]) {
                    Lookup::Found(functions) => functions,
                    Lookup::Unknown => return Comparison::Unknown,
                    Lookup::Missing => Vec::new(),
                };
                let expected = match kind {
                    'p' => FunctionKind::Procedure,
                    'a' => FunctionKind::Aggregate,
                    'w' => FunctionKind::Window,
                    _ => FunctionKind::Function,
                };
                let inferred = functions
                    .iter()
                    .filter(|function| function.kind == expected)
                    .count();
                if inferred == *overloads {
                    Comparison::Agrees
                } else {
                    Comparison::Differs(format!(
                        "{expected:?} {schema}.{name} has {inferred} overloads, not {overloads}"
                    ))
                }
            }
        }
    }

    /// The schemas, relations, types and functions that the catalog has and that aren't objects
    /// of the database, outside of the system schemas and `pg_temp`. The types are those that
    /// the database's objects list: no row types of relations, arrays, multiranges or shell
    /// types. Only objects that the catalog's lookups find are listed, not those it can't tell
    /// about.
    fn extra(catalog: &Catalog, objects: &[DatabaseObject]) -> Vec<String> {
        let Some(snapshot) = catalog.snapshot() else {
            return Vec::new();
        };
        let listed = |schema: &str| {
            !matches!(
                schema,
                "pg_catalog" | "information_schema" | "pg_toast" | "pg_temp"
            )
        };
        let has = |category: &str, schema: &str, name: &str| {
            objects.iter().any(|object| match object {
                DatabaseObject::Schema { name: x } => category == "schema" && x == name,
                DatabaseObject::Relation {
                    schema: s, name: n, ..
                } => category == "relation" && s == schema && n == name,
                DatabaseObject::Type {
                    schema: s, name: n, ..
                } => category == "type" && s == schema && n == name,
                DatabaseObject::Function {
                    schema: s, name: n, ..
                } => category == "function" && s == schema && n == name,
            })
        };
        let mut extra = Vec::new();
        for schema in &snapshot.schemas {
            if listed(&schema.name)
                && !has("schema", "", &schema.name)
                && matches!(catalog.schema(&schema.name), Lookup::Found(()))
            {
                extra.push(format!("schema {}", schema.name));
            }
        }
        for table in &snapshot.tables {
            if listed(&table.schema)
                && !has("relation", &table.schema, &table.name)
                && matches!(
                    catalog.relation(Some(&table.schema), &table.name, &[]),
                    Lookup::Found(_)
                )
            {
                extra.push(format!("relation {}.{}", table.schema, table.name));
            }
        }
        for type_ in &snapshot.types {
            let is_row_type = snapshot
                .tables
                .iter()
                .any(|table| table.schema == type_.schema && table.name == type_.name);
            if listed(&type_.schema)
                && !type_.is_array
                && !matches!(
                    type_.typtype.get(),
                    Some(TypeKind::Multirange | TypeKind::Pseudo)
                )
                && !is_row_type
                && !has("type", &type_.schema, &type_.name)
                && matches!(
                    catalog.type_(Some(&type_.schema), &type_.name, &[]),
                    Lookup::Found(_)
                )
            {
                extra.push(format!("type {}.{}", type_.schema, type_.name));
            }
        }
        let mut functions = snapshot
            .functions
            .iter()
            .filter(|function| listed(&function.schema))
            .map(|function| (function.schema.as_str(), function.name.as_str()))
            .collect::<Vec<_>>();
        functions.sort_unstable();
        functions.dedup();
        for (schema, name) in functions {
            if !has("function", schema, name)
                && matches!(catalog.functions(Some(schema), name, &[]), Lookup::Found(_))
            {
                extra.push(format!("function {schema}.{name}"));
            }
        }
        // The catalog's objects come in the order of its hash maps.
        extra.sort_unstable();
        extra
    }

    /// A type as `schema.name`, if it is known. An unknown literal is `pg_catalog.unknown`.
    fn type_name(catalog: &Catalog, ty: &Type) -> Option<String> {
        match ty {
            Type::UnknownLiteral => Some("pg_catalog.unknown".to_owned()),
            Type::Record(_) => Some("pg_catalog.record".to_owned()),
            Type::Named(id) => {
                let info = catalog.type_by_id(id).found()?;
                Some(format!("{}.{}", info.schema, info.name))
            }
        }
    }

    fn add(&mut self, other: CatalogObjects) {
        self.objects += other.objects;
        self.agree += other.agree;
        self.unknown += other.unknown;
        self.mismatches.extend(other.mismatches);
    }

    fn report(&self, version: &Version) -> String {
        let mut report = format!(
            "{}: {} objects of the databases after the files, {} as in the catalog, {} the \
             catalog can't tell about. {} mismatches\n\n",
            version.tag,
            self.objects,
            self.agree,
            self.unknown,
            self.mismatches.len()
        );
        for mismatch in &self.mismatches {
            report.push_str(mismatch);
            report.push('\n');
        }
        report
    }
}
