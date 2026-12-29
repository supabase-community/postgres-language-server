//! Integration tests for pglinter diagnostics
//!
//! These tests configure pglinter thresholds to 0% so rules fire deterministically.
//!
//! Note: These tests require the pglinter extension, which only the Linux test database (the
//! Docker image) has.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]
#![cfg(target_os = "linux")]

use pgls_analyse::{AnalysisFilter, RuleFilter};
use pgls_catalog::Snapshot;
use pgls_configuration::pglinter::{Base, Rules};
use pgls_configuration::rules::{RuleConfiguration, RulePlainConfiguration};
use pgls_console::fmt::{Formatter, HTML};
use pgls_diagnostics::{Diagnostic, LogCategory, Severity, Visit};
use pgls_pglinter::{PglinterDiagnostic, PglinterParams, run_pglinter};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::fmt::Write;
use std::io;

struct TestVisitor {
    logs: Vec<String>,
}

impl TestVisitor {
    fn new() -> Self {
        Self { logs: Vec::new() }
    }

    fn into_string(self) -> String {
        self.logs.join("\n")
    }
}

impl Visit for TestVisitor {
    fn record_log(
        &mut self,
        category: LogCategory,
        text: &dyn pgls_console::fmt::Display,
    ) -> io::Result<()> {
        let prefix = match category {
            LogCategory::None => "",
            LogCategory::Info => "[Info] ",
            LogCategory::Warn => "[Warn] ",
            LogCategory::Error => "[Error] ",
        };

        let mut buffer = vec![];
        let mut writer = HTML::new(&mut buffer);
        let mut formatter = Formatter::new(&mut writer);
        text.fmt(&mut formatter)?;

        let text_str = String::from_utf8(buffer).unwrap();
        self.logs.push(format!("{prefix}{text_str}"));
        Ok(())
    }
}

/// Configure pglinter for deterministic testing:
/// - Set all thresholds to 0% warning, 1% error so any violation triggers
/// - Disable cluster-level rules that depend on pg_hba.conf
async fn configure_pglinter_for_tests(pool: &PgPool) {
    // Set thresholds to 0% warning for deterministic behavior
    let rules_to_configure = [
        "B001", "B002", "B003", "B004", "B005", "B006", "B007", "B008", "B009", "B010", "B011",
        "B012", "S001", "S002", "S003", "S004", "S005",
    ];

    for rule in rules_to_configure {
        let _ = sqlx::query("SELECT pglinter.update_rule_levels($1, 0, 1)")
            .bind(rule)
            .execute(pool)
            .await;
    }

    // Disable cluster-level rules (depend on pg_hba.conf, not deterministic)
    for rule in ["C001", "C002", "C003"] {
        let _ = sqlx::query("SELECT pglinter.disable_rule($1)")
            .bind(rule)
            .execute(pool)
            .await;
    }
}

struct TestSetup<'a> {
    name: &'a str,
    setup: &'a str,
    test_db: &'a PgPool,
    /// Only include rules matching these prefixes (e.g., ["B001", "B005"])
    /// Empty means include all non-cluster rules
    rule_filter: Vec<&'a str>,
}

impl TestSetup<'_> {
    async fn test(self) {
        sqlx::raw_sql("CREATE EXTENSION IF NOT EXISTS pglinter")
            .execute(self.test_db)
            .await
            .expect("pglinter extension not available");

        configure_pglinter_for_tests(self.test_db).await;

        sqlx::raw_sql(sqlx::AssertSqlSafe(self.setup))
            .execute(self.test_db)
            .await
            .expect("Failed to setup test database");

        let snapshot = Snapshot::load(self.test_db)
            .await
            .expect("Failed to load snapshot");

        let filter = AnalysisFilter::default();
        let diagnostics = run_pglinter(
            PglinterParams {
                conn: self.test_db,
                snapshot: &snapshot,
                rules: None,
            },
            &filter,
        )
        .await
        .expect("Failed to run pglinter checks");

        // Filter diagnostics
        let filtered: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                let category = d.category().map(|c| c.name()).unwrap_or("");
                // Exclude cluster-level rules
                if category.contains("/cluster/") {
                    return false;
                }
                // Apply rule filter if specified
                if !self.rule_filter.is_empty() {
                    let rule_code = d.advices.rule_code.as_deref().unwrap_or("");
                    return self.rule_filter.contains(&rule_code);
                }
                true
            })
            .collect();

        // Sort by category for deterministic output
        let mut sorted = filtered;
        sorted.sort_by_key(|d| d.category().map(|c| c.name()).unwrap_or("unknown"));

        let content = if sorted.is_empty() {
            String::from("No Diagnostics")
        } else {
            let mut result = String::new();

            for (idx, diagnostic) in sorted.iter().enumerate() {
                if idx > 0 {
                    writeln!(&mut result).unwrap();
                    writeln!(&mut result, "---").unwrap();
                    writeln!(&mut result).unwrap();
                }

                let category_name = diagnostic.category().map(|c| c.name()).unwrap_or("unknown");
                writeln!(&mut result, "Category: {category_name}").unwrap();
                writeln!(&mut result, "Severity: {:?}", diagnostic.severity()).unwrap();

                let mut msg_content = vec![];
                let mut writer = HTML::new(&mut msg_content);
                let mut formatter = Formatter::new(&mut writer);
                diagnostic.message(&mut formatter).unwrap();
                writeln!(
                    &mut result,
                    "Message: {}",
                    String::from_utf8(msg_content).unwrap()
                )
                .unwrap();

                let mut visitor = TestVisitor::new();
                diagnostic.advices(&mut visitor).unwrap();
                let advice_text = visitor.into_string();
                if !advice_text.is_empty() {
                    writeln!(&mut result, "Advices:\n{advice_text}").unwrap();
                }
            }

            result
        };

        insta::with_settings!({
            prepend_module_to_snapshot => false,
        }, {
            insta::assert_snapshot!(self.name, content);
        });
    }
}

/// Test multiple issues at once
#[pgls_test_utils::db_test]
async fn multiple_issues(test_db: PgPool) {
    TestSetup {
        name: "multiple_issues",
        setup: r#"
            -- Table without primary key
            CREATE TABLE public.no_pk (
                name text
            );

            -- Table with uppercase name
            CREATE TABLE public."BadName" (
                id serial PRIMARY KEY
            );

            -- FK without index
            CREATE TABLE public.ref_parent (
                id serial PRIMARY KEY
            );

            CREATE TABLE public.ref_child (
                id serial PRIMARY KEY,
                parent_id integer REFERENCES public.ref_parent(id)
            );
        "#,
        test_db: &test_db,
        rule_filter: vec!["B001", "B003", "B005"],
    }
    .test()
    .await;
}

/// A table that violates B001.
const SETUP: &str = "
    create extension if not exists pglinter;
    create table public.no_pk (name text);
";

/// Replaces pglinter.get_violations() with one that fails.
const FAILING_VIOLATIONS: &str = "
    alter extension pglinter drop function pglinter.get_violations();
    drop function pglinter.get_violations();
    create function pglinter.get_violations()
    returns table (rule_code text, classid int, objid int, objsubid int, message text)
    language plpgsql as $$ begin raise exception 'no violations today'; end $$;
";

/// A pool that may open more connections than a run needs, as that of the workspace.
fn client(test_db: &PgPool) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(test_db.connect_options().as_ref().clone())
}

/// Runs `setup`, and then the rule B001 on the connections of `pool`.
async fn run_b001(
    test_db: &PgPool,
    pool: &PgPool,
    setup: &'static str,
) -> Result<Vec<PglinterDiagnostic>, sqlx::Error> {
    sqlx::raw_sql(setup).execute(test_db).await.unwrap();
    let snapshot = Snapshot::load(test_db).await.unwrap();
    run_pglinter(
        PglinterParams {
            conn: pool,
            snapshot: &snapshot,
            rules: None,
        },
        &AnalysisFilter::from_enabled_rules(&[RuleFilter::Rule(
            "base",
            "howManyTableWithoutPrimaryKey",
        )]),
    )
    .await
}

fn categories(diagnostics: &[PglinterDiagnostic]) -> Vec<&str> {
    diagnostics.iter().map(|d| d.category.name()).collect()
}

/// Opening a second connection takes longer than all the queries, and small databases have few.
#[pgls_test_utils::db_test]
async fn a_run_uses_one_connection(test_db: PgPool) {
    sqlx::raw_sql(SETUP).execute(&test_db).await.unwrap();
    let pool = client(&test_db);
    let diagnostics = run_b001(&test_db, &pool, "").await.unwrap();
    assert_eq!(
        categories(&diagnostics),
        ["pglinter/base/howManyTableWithoutPrimaryKey"]
    );
    assert_eq!(pool.size(), 1);
    pool.close().await;
}

/// pglinter has the table with the messages since v1.1.0. Without it, ours are used. The installed
/// version reads the table in get_violations() too, so the test replaces the function.
#[pgls_test_utils::db_test]
async fn reports_violations_without_rule_messages(test_db: PgPool) {
    sqlx::raw_sql(SETUP).execute(&test_db).await.unwrap();
    let with_messages = run_b001(&test_db, &test_db, "").await.unwrap();
    let without_messages = run_b001(
        &test_db,
        &test_db,
        "alter table pglinter.rule_messages rename to not_rule_messages;
        alter extension pglinter drop function pglinter.get_violations();
        drop function pglinter.get_violations();
        create function pglinter.get_violations()
        returns table (rule_code text, classid int, objid int, objsubid int)
        language sql as $$
            select 'B001', 'pg_class'::regclass::oid::int, 'public.no_pk'::regclass::oid::int, 0
        $$;",
    )
    .await
    .unwrap();
    assert_eq!(categories(&with_messages), categories(&without_messages));
    assert_eq!(with_messages[0].db_object, without_messages[0].db_object);
    assert_ne!(with_messages[0].message, without_messages[0].message);
}

/// If the extension disables every rule of the configuration, the violations aren't queried.
#[pgls_test_utils::db_test]
async fn reports_disabled_rules_without_querying_violations(test_db: PgPool) {
    sqlx::raw_sql(SETUP).execute(&test_db).await.unwrap();
    sqlx::raw_sql(FAILING_VIOLATIONS)
        .execute(&test_db)
        .await
        .unwrap();
    let diagnostics = run_b001(&test_db, &test_db, "select pglinter.disable_rule('B001')")
        .await
        .unwrap();
    assert_eq!(
        diagnostics,
        [PglinterDiagnostic::rule_disabled_in_extension("B001")]
    );
}

#[pgls_test_utils::db_test]
async fn reports_a_missing_extension_without_connecting(test_db: PgPool) {
    let pool = client(&test_db);
    let diagnostics = run_b001(&test_db, &pool, "drop extension if exists pglinter")
        .await
        .unwrap();
    assert_eq!(diagnostics, [PglinterDiagnostic::extension_not_installed()]);
    assert_eq!(pool.size(), 0);
}

/// The violations fail after the messages of the same round trip arrived. The run fails too, and
/// leaves a connection that works.
#[pgls_test_utils::db_test]
async fn a_failing_query_fails_the_run(test_db: PgPool) {
    sqlx::raw_sql(SETUP).execute(&test_db).await.unwrap();
    let pool = client(&test_db);
    let error = run_b001(&test_db, &pool, FAILING_VIOLATIONS)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no violations today"), "{error}");

    let mut connection = pool.acquire().await.unwrap();
    let one: i32 = sqlx::query_scalar("select 1")
        .fetch_one(&mut *connection)
        .await
        .unwrap();
    assert_eq!(one, 1);
    drop(connection);
    pool.close().await;
}

/// A configured level replaces the one of the extension.
#[pgls_test_utils::db_test]
async fn configured_level_sets_the_severity(test_db: PgPool) {
    sqlx::raw_sql(SETUP).execute(&test_db).await.unwrap();
    configure_pglinter_for_tests(&test_db).await;
    let snapshot = Snapshot::load(&test_db).await.unwrap();

    for (level, expected) in [
        (None, Severity::Warning),
        (Some(RulePlainConfiguration::Error), Severity::Error),
        (Some(RulePlainConfiguration::Info), Severity::Information),
    ] {
        let rules = Rules {
            base: Some(Base {
                how_many_table_without_primary_key: level.map(RuleConfiguration::Plain),
                ..Default::default()
            }),
            ..Default::default()
        };
        let diagnostics = run_pglinter(
            PglinterParams {
                conn: &test_db,
                snapshot: &snapshot,
                rules: Some(&rules),
            },
            &AnalysisFilter::default(),
        )
        .await
        .unwrap();
        let severities: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.category.name() == "pglinter/base/howManyTableWithoutPrimaryKey")
            .map(|d| d.severity)
            .collect();
        assert_eq!(severities, [expected]);
    }
}
