#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_analyse::{AnalysisFilter, RuleCategories, RuleFilter};
use pgls_configuration::StringSet;
use pgls_configuration::rules::RuleConfiguration;
use pgls_configuration::splinter::{
    Performance, Rules, SplinterConfiguration, SplinterRuleOptions,
};
use pgls_console::fmt::{Formatter, HTML};
use pgls_diagnostics::{Diagnostic, LogCategory, Severity, Visit};
use pgls_splinter::{SplinterParams, run_splinter};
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

struct TestSetup<'a> {
    name: &'a str,
    setup: &'a str,
    test_db: &'a PgPool,
}

impl TestSetup<'_> {
    async fn test(self) {
        // Run setup SQL
        sqlx::raw_sql(sqlx::AssertSqlSafe(self.setup))
            .execute(self.test_db)
            .await
            .expect("Failed to setup test database");

        // Run splinter checks with all rules enabled
        let filter = AnalysisFilter::default();
        let diagnostics = run_splinter(
            SplinterParams {
                conn: self.test_db,
                config: None,
            },
            &filter,
        )
        .await
        .expect("Failed to run splinter checks");

        let content = if diagnostics.is_empty() {
            String::from("No Diagnostics")
        } else {
            let mut result = String::new();

            for (idx, diagnostic) in diagnostics.iter().enumerate() {
                if idx > 0 {
                    writeln!(&mut result).unwrap();
                    writeln!(&mut result, "---").unwrap();
                    writeln!(&mut result).unwrap();
                }

                // Write category
                let category_name = diagnostic.category().map(|c| c.name()).unwrap_or("unknown");
                writeln!(&mut result, "Category: {category_name}").unwrap();

                // Write severity
                writeln!(&mut result, "Severity: {:?}", diagnostic.severity()).unwrap();

                // Write message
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

                // Write advices using custom visitor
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

#[pgls_test_utils::db_test]
async fn policy_exists_rls_disabled(test_db: PgPool) {
    TestSetup {
        name: "policy_exists_rls_disabled",
        setup: r#"
            create table public.documents (
                id serial primary key,
                content text not null
            );

            create policy "documents_policy"
                on public.documents
                for select
                to public
                using (true);
        "#,
        test_db: &test_db,
    }
    .test()
    .await;
}

#[pgls_test_utils::db_test]
async fn no_issues(test_db: PgPool) {
    TestSetup {
        name: "no_issues",
        setup: r#"
            create table public.clean_table (
                id serial primary key,
                name text not null
            );
        "#,
        test_db: &test_db,
    }
    .test()
    .await;
}

#[pgls_test_utils::db_test]
async fn multiple_issues(test_db: PgPool) {
    TestSetup {
        name: "multiple_issues",
        setup: r#"
            -- Table without primary key
            create table public.no_pk_table (
                name text
            );

            -- Table with unindexed foreign key
            create table public.parent_table (
                id serial primary key
            );

            create table public.child_table (
                id serial primary key,
                parent_id integer not null references public.parent_table(id)
            );
        "#,
        test_db: &test_db,
    }
    .test()
    .await;
}

#[pgls_test_utils::db_test]
async fn generic_rules_run(test_db: PgPool) {
    let filter = AnalysisFilter::default();
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &filter,
    )
    .await
    .expect("Should not error on a clean database");

    assert!(
        diagnostics.is_empty(),
        "Expected empty diagnostics for a clean database, but got {} diagnostics",
        diagnostics.len()
    );

    // Now create a table with a generic issue (no primary key)
    sqlx::raw_sql("CREATE TABLE public.test_table (name text)")
        .execute(&test_db)
        .await
        .expect("Failed to create test table");

    let filter = AnalysisFilter::default();
    let diagnostics_with_issue = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &filter,
    )
    .await
    .expect("Should not error when checking for issues");

    assert!(
        !diagnostics_with_issue.is_empty(),
        "Expected to detect generic issues (no primary key)"
    );
}

#[pgls_test_utils::db_test]
async fn ignore_filtering_filters_matching_objects(test_db: PgPool) {
    // Create multiple tables without primary keys
    sqlx::raw_sql(
        r#"
        CREATE TABLE public.ignored_table (name text);
        CREATE TABLE public.another_ignored (name text);
        CREATE TABLE public.not_ignored (name text);
        "#,
    )
    .execute(&test_db)
    .await
    .expect("Failed to create test tables");

    // First, run without any ignore config - should get diagnostics for all 3 tables
    let filter = AnalysisFilter::default();
    let diagnostics_without_ignore = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");

    // Filter to only noPrimaryKey diagnostics
    let no_pk_diagnostics: Vec<_> = diagnostics_without_ignore
        .iter()
        .filter(|d| d.category.name().contains("noPrimaryKey"))
        .collect();

    assert_eq!(
        no_pk_diagnostics.len(),
        3,
        "Expected 3 noPrimaryKey diagnostics without ignore config, got {}",
        no_pk_diagnostics.len()
    );

    // Now run with ignore config that filters out some tables
    let splinter_config = SplinterConfiguration {
        rules: Rules {
            recommended: None,
            all: None,
            performance: Some(Performance {
                recommended: None,
                all: None,
                auth_rls_initplan: None,
                duplicate_index: None,
                multiple_permissive_policies: None,
                no_primary_key: Some(RuleConfiguration::WithOptions(
                    pgls_configuration::rules::RuleWithOptions {
                        level: pgls_configuration::rules::RulePlainConfiguration::Warn,
                        options: SplinterRuleOptions {
                            ignore: vec![
                                "public.ignored_table".to_string(),
                                "public.another_*".to_string(), // glob pattern
                            ],
                        },
                    },
                )),
                table_bloat: None,
                unindexed_foreign_keys: None,
                unused_index: None,
            }),
            security: None,
        },
        ..Default::default()
    };

    let diagnostics_with_ignore = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: Some(&splinter_config),
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks with ignore config");

    // Filter to only noPrimaryKey diagnostics
    let no_pk_diagnostics_filtered: Vec<_> = diagnostics_with_ignore
        .iter()
        .filter(|d| d.category.name().contains("noPrimaryKey"))
        .collect();

    assert_eq!(
        no_pk_diagnostics_filtered.len(),
        1,
        "Expected 1 noPrimaryKey diagnostic after ignore filtering (only public.not_ignored), got {}",
        no_pk_diagnostics_filtered.len()
    );

    // Verify the remaining diagnostic is for public.not_ignored
    let remaining = &no_pk_diagnostics_filtered[0];
    assert_eq!(
        remaining.advices.schema.as_deref(),
        Some("public"),
        "Expected schema 'public'"
    );
    assert_eq!(
        remaining.advices.object_name.as_deref(),
        Some("not_ignored"),
        "Expected object_name 'not_ignored'"
    );
}

#[pgls_test_utils::db_test]
async fn ignore_filtering_with_schema_wildcard(test_db: PgPool) {
    // Create a schema and tables
    sqlx::raw_sql(
        r#"
        CREATE SCHEMA audit;
        CREATE TABLE audit.log1 (data text);
        CREATE TABLE audit.log2 (data text);
        CREATE TABLE public.regular_table (data text);
        "#,
    )
    .execute(&test_db)
    .await
    .expect("Failed to create test tables");

    // Run with ignore config that filters out all audit schema tables
    let splinter_config = SplinterConfiguration {
        rules: Rules {
            recommended: None,
            all: None,
            performance: Some(Performance {
                recommended: None,
                all: None,
                auth_rls_initplan: None,
                duplicate_index: None,
                multiple_permissive_policies: None,
                no_primary_key: Some(RuleConfiguration::WithOptions(
                    pgls_configuration::rules::RuleWithOptions {
                        level: pgls_configuration::rules::RulePlainConfiguration::Warn,
                        options: SplinterRuleOptions {
                            ignore: vec!["audit.*".to_string()],
                        },
                    },
                )),
                table_bloat: None,
                unindexed_foreign_keys: None,
                unused_index: None,
            }),
            security: None,
        },
        ..Default::default()
    };

    let filter = AnalysisFilter::default();
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: Some(&splinter_config),
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");

    // Filter to only noPrimaryKey diagnostics
    let no_pk_diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.category.name().contains("noPrimaryKey"))
        .collect();

    // Should only have the public.regular_table diagnostic
    assert_eq!(
        no_pk_diagnostics.len(),
        1,
        "Expected 1 noPrimaryKey diagnostic (audit tables should be ignored), got {}",
        no_pk_diagnostics.len()
    );

    assert_eq!(
        no_pk_diagnostics[0].advices.schema.as_deref(),
        Some("public"),
        "Expected remaining diagnostic to be in public schema"
    );
    assert_eq!(
        no_pk_diagnostics[0].advices.object_name.as_deref(),
        Some("regular_table"),
        "Expected remaining diagnostic to be for regular_table"
    );
}

#[pgls_test_utils::db_test]
async fn global_ignore_filters_all_rules(test_db: PgPool) {
    // Create tables in different schemas
    sqlx::raw_sql(
        r#"
        CREATE SCHEMA audit;
        CREATE TABLE audit.log_table (data text);
        CREATE TABLE public.ignored_table (data text);
        CREATE TABLE public.kept_table (data text);
        "#,
    )
    .execute(&test_db)
    .await
    .expect("Failed to create test tables");

    // Run with global ignore config that filters out audit schema and a specific table
    let splinter_config = SplinterConfiguration {
        ignore: StringSet::from_iter(["audit.*".to_string(), "public.ignored_table".to_string()]),
        ..Default::default()
    };

    let filter = AnalysisFilter::default();
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: Some(&splinter_config),
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");

    // Filter to only noPrimaryKey diagnostics
    let no_pk_diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.category.name().contains("noPrimaryKey"))
        .collect();

    // Should only have the public.kept_table diagnostic
    assert_eq!(
        no_pk_diagnostics.len(),
        1,
        "Expected 1 noPrimaryKey diagnostic (audit.* and public.ignored_table should be globally ignored), got {}",
        no_pk_diagnostics.len()
    );

    assert_eq!(
        no_pk_diagnostics[0].advices.schema.as_deref(),
        Some("public"),
        "Expected remaining diagnostic to be in public schema"
    );
    assert_eq!(
        no_pk_diagnostics[0].advices.object_name.as_deref(),
        Some("kept_table"),
        "Expected remaining diagnostic to be for kept_table"
    );
}

#[pgls_test_utils::db_test]
async fn global_ignore_combined_with_per_rule_ignore(test_db: PgPool) {
    // Create tables to test combined ignore behavior
    sqlx::raw_sql(
        r#"
        CREATE TABLE public.globally_ignored (data text);
        CREATE TABLE public.rule_ignored (data text);
        CREATE TABLE public.kept (data text);
        "#,
    )
    .execute(&test_db)
    .await
    .expect("Failed to create test tables");

    // Run with both global and per-rule ignore
    let splinter_config = SplinterConfiguration {
        ignore: StringSet::from_iter(["public.globally_ignored".to_string()]),
        rules: Rules {
            recommended: None,
            all: None,
            performance: Some(Performance {
                recommended: None,
                all: None,
                auth_rls_initplan: None,
                duplicate_index: None,
                multiple_permissive_policies: None,
                no_primary_key: Some(RuleConfiguration::WithOptions(
                    pgls_configuration::rules::RuleWithOptions {
                        level: pgls_configuration::rules::RulePlainConfiguration::Warn,
                        options: SplinterRuleOptions {
                            ignore: vec!["public.rule_ignored".to_string()],
                        },
                    },
                )),
                table_bloat: None,
                unindexed_foreign_keys: None,
                unused_index: None,
            }),
            security: None,
        },
        ..Default::default()
    };

    let filter = AnalysisFilter::default();
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: Some(&splinter_config),
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");

    // Filter to only noPrimaryKey diagnostics
    let no_pk_diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.category.name().contains("noPrimaryKey"))
        .collect();

    // Should only have the public.kept diagnostic
    assert_eq!(
        no_pk_diagnostics.len(),
        1,
        "Expected 1 noPrimaryKey diagnostic (globally_ignored and rule_ignored should be filtered), got {}",
        no_pk_diagnostics.len()
    );

    assert_eq!(
        no_pk_diagnostics[0].advices.object_name.as_deref(),
        Some("kept"),
        "Expected remaining diagnostic to be for kept"
    );
}

/// A configured rule level replaces the level of the query: `noPrimaryKey` reports `INFO`.
#[pgls_test_utils::db_test]
async fn configured_level_sets_the_severity(test_db: PgPool) {
    sqlx::raw_sql("CREATE TABLE public.no_pk (data text);")
        .execute(&test_db)
        .await
        .expect("Failed to create test tables");

    let splinter_config = SplinterConfiguration {
        rules: Rules {
            recommended: None,
            all: None,
            performance: Some(Performance {
                recommended: None,
                all: None,
                auth_rls_initplan: None,
                duplicate_index: None,
                multiple_permissive_policies: None,
                no_primary_key: Some(RuleConfiguration::Plain(
                    pgls_configuration::rules::RulePlainConfiguration::Error,
                )),
                table_bloat: None,
                unindexed_foreign_keys: None,
                unused_index: None,
            }),
            security: None,
        },
        ..Default::default()
    };

    let filter = AnalysisFilter::default();
    let severities = |diagnostics: Vec<pgls_splinter::SplinterDiagnostic>| {
        diagnostics
            .into_iter()
            .filter(|d| d.category.name() == "splinter/performance/noPrimaryKey")
            .map(|d| d.severity)
            .collect::<Vec<_>>()
    };

    let unconfigured = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");
    assert_eq!(severities(unconfigured), [Severity::Information]);

    let configured = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: Some(&splinter_config),
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");
    assert_eq!(severities(configured), [Severity::Error]);
}

/// Objects that belong to an extension are skipped through `pg_depend` rows with
/// `deptype = 'e'`. The joins also filter on `classid` so that Postgres can use
/// `pg_depend_depender_index`; this checks they still match the right catalog:
/// `pg_class` for the table, `pg_proc` for the function.
#[pgls_test_utils::db_test]
async fn extension_members_are_not_reported(test_db: PgPool) {
    TestSetup {
        name: "extension_members_are_not_reported",
        setup: r#"
            create schema ext;
            create extension citext schema ext;

            create table public.ext_table (title text);
            create function public.ext_fn() returns int language sql as 'select 1';
            alter extension citext add table public.ext_table;
            alter extension citext add function public.ext_fn();

            create table public.own_table (title text);
            create function public.own_fn() returns int language sql as 'select 1';
        "#,
        test_db: &test_db,
    }
    .test()
    .await;
}

/// The migrations of the test database create the Supabase roles, so the rules that require them
/// run.
#[pgls_test_utils::db_test]
async fn supabase_rules_run_with_the_supabase_roles(test_db: PgPool) {
    sqlx::raw_sql(
        "create table public.notes (id int primary key);
        alter table public.notes enable row level security;
        create policy open_update on public.notes for update using (true);",
    )
    .execute(&test_db)
    .await
    .expect("Failed to set up the database");

    let enabled_rules = [RuleFilter::Rule("security", "rlsPolicyAlwaysTrue")];
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &AnalysisFilter {
            categories: RuleCategories::all(),
            ..AnalysisFilter::from_enabled_rules(&enabled_rules)
        },
    )
    .await
    .expect("Failed to run splinter checks");

    let categories: Vec<_> = diagnostics.iter().map(|d| d.category.name()).collect();
    assert_eq!(categories, ["splinter/security/rlsPolicyAlwaysTrue"]);
}

/// The rules run with an empty search path. The connection goes back to the pool with its own one,
/// both after a run that succeeds and after one that fails.
#[pgls_test_utils::db_test]
async fn the_pooled_connection_keeps_its_search_path(test_db: PgPool) {
    // One connection, so that the pool hands out the one of the run.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*test_db.connect_options()).clone())
        .await
        .expect("a connection");
    sqlx::raw_sql(
        "create table public.no_pk (data text);
        set search_path = pg_temp, public;",
    )
    .execute(&pool)
    .await
    .expect("Failed to set up the database");

    let session = || {
        sqlx::query_as::<_, (i32, String)>(
            "select pg_backend_pid(), current_setting('search_path')",
        )
        .fetch_one(&pool)
    };
    let before = session().await.expect("the session");
    assert_eq!(before.1, "pg_temp, public");

    let enabled_rules = [RuleFilter::Rule("performance", "noPrimaryKey")];
    let filter = AnalysisFilter {
        categories: RuleCategories::all(),
        ..AnalysisFilter::from_enabled_rules(&enabled_rules)
    };
    let run = || {
        run_splinter(
            SplinterParams {
                conn: &pool,
                config: None,
            },
            &filter,
        )
    };

    let diagnostics = run().await.expect("Failed to run splinter checks");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(session().await.expect("the session"), before);

    // The role check still succeeds, the query of the rule doesn't.
    sqlx::raw_sql("revoke select on pg_catalog.pg_class from public; set role anon;")
        .execute(&pool)
        .await
        .expect("Failed to revoke the privilege");
    let error = run().await.expect_err("anon can't read pg_class");
    let code = error.as_database_error().and_then(|err| err.code());
    assert_eq!(code.as_deref(), Some("42501"), "{error}");
    assert_eq!(session().await.expect("the session"), before);
}

/// The first query of the run names the columns of all, so the query of a rule that runs alone has
/// to name them right.
#[pgls_test_utils::db_test]
async fn unsupported_reg_types_runs_alone(test_db: PgPool) {
    sqlx::raw_sql("CREATE TABLE public.reg_t (id int primary key, c regcollation);")
        .execute(&test_db)
        .await
        .expect("Failed to create test table");
    let enabled = [RuleFilter::Rule("security", "unsupportedRegTypes")];
    let filter = AnalysisFilter {
        enabled_rules: Some(&enabled),
        ..Default::default()
    };
    let diagnostics = run_splinter(
        SplinterParams {
            conn: &test_db,
            config: None,
        },
        &filter,
    )
    .await
    .expect("Failed to run splinter checks");
    assert_eq!(diagnostics.len(), 1);
}
