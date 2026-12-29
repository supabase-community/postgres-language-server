use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::{fmt::Write, slice};

use anyhow::{bail, Context};
use pgls_analyse::{
    AnalysisFilter, GroupCategory, RegistryVisitor, RuleCategory, RuleFilter, RuleGroup, RuleMeta,
    RuleMetadata,
};
use pgls_analyser::{Analyser, AnalyserConfig, LinterOptions};
use pgls_catalog::CatalogBase;
use pgls_console::{markup, Console};
use pgls_diagnostics::{Diagnostic, DiagnosticExt, PrintDiagnostic};
use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_walk::AnalysableStatement;
use pgls_workspace::settings::Settings;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

pub fn check_rules() -> anyhow::Result<()> {
    #[derive(Default)]
    struct LintRulesVisitor {
        groups: BTreeMap<&'static str, BTreeMap<&'static str, RuleMetadata>>,
    }

    impl LintRulesVisitor {
        fn push_rule<R>(&mut self)
        where
            R: RuleMeta + 'static,
        {
            self.groups
                .entry(<R::Group as RuleGroup>::NAME)
                .or_default()
                .insert(R::METADATA.name, R::METADATA);
        }
    }

    impl RegistryVisitor for LintRulesVisitor {
        fn record_category<C: GroupCategory>(&mut self) {
            if matches!(C::CATEGORY, RuleCategory::Lint) {
                C::record_groups(self);
            }
        }

        fn record_rule<R>(&mut self)
        where
            R: RuleMeta + 'static,
        {
            self.push_rule::<R>()
        }
    }

    let mut visitor = LintRulesVisitor::default();
    pgls_analyser::visit_registry(&mut visitor);

    let LintRulesVisitor { groups } = visitor;

    // The catalog that `docs_codegen` runs the examples against.
    let version = pgls_postgres_regress::versions()
        .pop()
        .context("no recorded catalog")?;
    let snapshot: pgls_catalog::Snapshot =
        serde_json::from_str(&version.catalog_json()).context("parse the built-in catalog")?;
    let catalog = Arc::new(CatalogBase::new(Arc::new(snapshot)));

    for (group, rules) in groups {
        for (_, meta) in rules {
            parse_documentation(group, meta.name, meta.docs, &catalog)?;
        }
    }

    Ok(())
}

/// Parse and analyze the provided code block, and asserts that it emits
/// exactly zero or one diagnostic depending on the value of `expect_diagnostic`.
/// That diagnostic is then emitted as text into the `content` buffer
fn assert_lint(
    group: &'static str,
    rule: &'static str,
    test: &CodeBlockTest,
    code: &str,
    catalog: &Arc<CatalogBase>,
) -> anyhow::Result<()> {
    let file_path = format!("code-block.{}", test.tag);
    let mut diagnostic_count = 0;
    let mut all_diagnostics = vec![];
    let mut has_error = false;
    let mut write_diagnostic = |code: &str, diag: pgls_diagnostics::Error| {
        all_diagnostics.push(diag);
        // Fail the test if the analysis returns more diagnostics than expected
        if test.expect_diagnostic {
            // Print all diagnostics to help the user
            if all_diagnostics.len() > 1 {
                let mut console = pgls_console::EnvConsole::default();
                for diag in all_diagnostics.iter() {
                    console.println(
                        pgls_console::LogLevel::Error,
                        markup! {
                            {PrintDiagnostic::verbose(diag)}
                        },
                    );
                }
                has_error = true;
                bail!("Analysis of '{group}/{rule}' on the following code block returned multiple diagnostics.\n\n{code}");
            }
        } else {
            // Print all diagnostics to help the user
            let mut console = pgls_console::EnvConsole::default();
            for diag in all_diagnostics.iter() {
                console.println(
                    pgls_console::LogLevel::Error,
                    markup! {
                        {PrintDiagnostic::verbose(diag)}
                    },
                );
            }
            has_error = true;
            bail!("Analysis of '{group}/{rule}' on the following code block returned an unexpected diagnostic.\n\n{code}");
        }
        diagnostic_count += 1;
        Ok(())
    };

    if test.ignore {
        return Ok(());
    }

    let rule_filter = RuleFilter::Rule(group, rule);
    let filter = AnalysisFilter {
        enabled_rules: Some(slice::from_ref(&rule_filter)),
        ..AnalysisFilter::default()
    };
    let settings = Settings::default();
    let options = LinterOptions::default();
    let analyser = Analyser::new(AnalyserConfig {
        options: &options,
        filter,
    });

    let result = pgls_statement_splitter::split(code);
    let mut stmts = Vec::new();
    for stmt_range in &result.ranges {
        let sql = &code[*stmt_range];
        match pgls_query::parse(sql) {
            Ok(ast) => {
                if let Some(root) = ast.into_root() {
                    // The statements of a function body follow the function, like in the
                    // workspace.
                    let body = AnalysableStatement::function_body(&root, sql, *stmt_range);
                    stmts.push(AnalysableStatement::new(root, *stmt_range).with_sql(sql));
                    stmts.extend(body);
                }
            }
            Err(e) => {
                let error = SyntaxDiagnostic::from(e)
                    .with_file_path(&file_path)
                    .with_file_source_code(code);
                write_diagnostic(code, error)?;
            }
        };
    }

    // Every rule gets the database, like in the workspace, and the typecheck rules only run with
    // one. Examples run against the built-in catalog and create everything else themselves.
    let is_typecheck = group == pgls_analyser::TYPECHECK_GROUP;
    let diagnostics = analyser
        .analyse(pgls_analyser::AnalyserParams {
            stmts: stmts.into(),
            catalog_base: (!test.no_catalog).then(|| Arc::clone(catalog)),
            search_path: vec!["public".into()],
            typecheck: is_typecheck,
            ..Default::default()
        })
        .diagnostics;
    for rule_diag in diagnostics {
        let diag = pgls_diagnostics::serde::Diagnostic::new(rule_diag);

        let category = diag.category().context("linter diagnostic has no code")?;
        let severity = settings.get_severity_from_rule_code(category).context(
            "If you see this error, it means you need to run cargo codegen-configuration",
        )?;

        let error = diag
            .with_severity(severity)
            .with_file_path(&file_path)
            .with_file_source_code(code);

        write_diagnostic(code, error)?;
    }
    if !result.errors.is_empty() {
        // Print all diagnostics to help the user
        let mut console = pgls_console::EnvConsole::default();
        for err in result.errors {
            console.println(
                pgls_console::LogLevel::Error,
                markup! {
                    {PrintDiagnostic::verbose(&err)}
                },
            );
        }
        bail!("Analysis of '{group}/{rule}' on the following code block returned a scan diagnostic.\n\n{code}");
    }
    if test.expect_diagnostic && diagnostic_count == 0 {
        bail!("Analysis of '{group}/{rule}' on the following code block returned no diagnostic, but it is marked with `expect_diagnostic`.\n\n{code}");
    }

    Ok(())
}

struct CodeBlockTest {
    tag: String,
    expect_diagnostic: bool,
    ignore: bool,
    /// Whether the example runs without a database, like a spec with `-- catalog: none`.
    no_catalog: bool,
}

impl FromStr for CodeBlockTest {
    type Err = anyhow::Error;

    fn from_str(input: &str) -> anyhow::Result<Self> {
        // This is based on the parsing logic for code block languages in `rustdoc`:
        // https://github.com/rust-lang/rust/blob/6ac8adad1f7d733b5b97d1df4e7f96e73a46db42/src/librustdoc/html/markdown.rs#L873
        let tokens = input
            .split([',', ' ', '\t'])
            .map(str::trim)
            .filter(|token| !token.is_empty());

        let mut test = CodeBlockTest {
            tag: String::new(),
            expect_diagnostic: false,
            ignore: false,
            no_catalog: false,
        };

        for token in tokens {
            match token {
                // Other attributes
                "expect_diagnostic" => test.expect_diagnostic = true,
                "ignore" => test.ignore = true,
                "no_catalog" => test.no_catalog = true,
                // Regard as language tags, last one wins
                _ => test.tag = token.to_string(),
            }
        }

        Ok(test)
    }
}

/// Parse the documentation fragment for a lint rule (in markdown) and lint the code blcoks.
fn parse_documentation(
    group: &'static str,
    rule: &'static str,
    docs: &'static str,
    catalog: &Arc<CatalogBase>,
) -> anyhow::Result<()> {
    let parser = Parser::new(docs);

    // Tracks the content of the current code block if it's using a
    // language supported for analysis
    let mut language = None;
    for event in parser {
        match event {
            // CodeBlock-specific handling
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(meta))) => {
                // Track the content of code blocks to pass them through the analyser
                let test = CodeBlockTest::from_str(meta.as_ref())?;
                language = Some((test, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((test, block)) = language.take() {
                    assert_lint(group, rule, &test, &block, catalog)?;
                }
            }
            Event::Text(text) => {
                if let Some((_, block)) = &mut language {
                    write!(block, "{text}")?;
                }
            }
            // We don't care other events
            _ => {}
        }
    }

    Ok(())
}
