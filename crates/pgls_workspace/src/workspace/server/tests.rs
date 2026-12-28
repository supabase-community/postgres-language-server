use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use pgls_analyse::{Applicability, RuleCategories};
use pgls_configuration::{Merge, StringSet};
use pgls_configuration::{
    PartialConfiguration, PartialFormatConfiguration, PartialTypecheckConfiguration,
    database::PartialDatabaseConfiguration,
    files::PartialFilesConfiguration,
    migrations::{MigrationTool, PartialMigrationsConfiguration},
    pglinter::PartialPglinterConfiguration,
    splinter::PartialSplinterConfiguration,
};

use pgls_configuration::ConfigurationPathHint;
use pgls_diagnostics::{Diagnostic, Severity};
use pgls_fs::{ConfigName, FileSystem, FindFiles, MemoryFileSystem, PgLSPath};
use pgls_text_size::{TextRange, TextSize};
use sqlx::{Executor, PgPool, Row};

use crate::features::code_actions::execute_statement::PLACEHOLDER_EXECUTION_DISABLED;
use crate::{
    DynRef, Workspace, WorkspaceError,
    configuration::{
        ConfigurationLayers, ConfigureProjectParams, IncompleteSearch, NestedConfigurationSearch,
        VcsIntegration, apply_nested_configurations, configure_project,
        is_searched_for_configuration, load_configuration,
    },
    features::code_actions::{
        ActionCategory, CodeActionKind, CodeActionsParams, CommandAction, CommandActionCategory,
        EXECUTE_STATEMENT_MAX_RESULT_SIZE, EXECUTE_STATEMENT_MAX_ROWS,
        EXECUTE_STATEMENT_MAX_VALUE_SIZE, ExecuteStatementError, ExecuteStatementParams,
        ExecuteStatementResult, FixFileMode, FixFileParams, RangeEdit, RefactorKind,
    },
    features::diagnostics::PullDatabaseDiagnosticsParams,
    features::format::PullFileFormattingParams,
    features::goto_definition::GoToDefinitionParams,
    features::inlay_hints::{InlayHint, InlayHintKind, PullInlayHintsParams},
    features::on_hover::OnHoverParams,
    features::references::FindReferencesParams,
    features::semantic_tokens::{PullSemanticTokensParams, SemanticTokenKind},
    settings::FilesSettings,
    workspace::{
        FindProjectParams, IsPathIgnoredParams, OpenFileParams, ProjectKey,
        RegisterProjectFolderParams, StatementId, UnregisterProjectFolderParams,
        UpdateNestedSettingsParams, UpdateSettingsParams,
        server::{
            BackoffDurations, Clock, WorkspaceServer,
            catalogs::CatalogStatus,
            connection_key::ConnectionKey,
            relation_sizes::tests::{Proxy, Slow},
        },
    },
};

/// A workspace with a project without a folder, which every file belongs to.
fn get_test_workspace(
    partial_config: Option<PartialConfiguration>,
) -> Result<(WorkspaceServer, ProjectKey), WorkspaceError> {
    let workspace = WorkspaceServer::new();

    let project_key = workspace.register_project_folder(RegisterProjectFolderParams {
        path: None,
        real_path: None,
    })?;

    workspace.update_settings(UpdateSettingsParams {
        project_key,
        configuration: partial_config.unwrap_or(PartialConfiguration::init()),
        gitignore_matches: vec![],
        vcs_base_path: None,
        workspace_directory: None,
        replace: false,
    })?;

    Ok((workspace, project_key))
}

/// The diagnostics say which version of the document they are for, so that the language server
/// doesn't convert them with the line index of another one. A second open without a close
/// replaces the document, so the diagnostics are for the new text.
#[test]
fn pulled_diagnostics_are_for_the_version_of_the_document() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let pull = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
    };

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "select 1;".into(),
            version: 3,
        })
        .expect("Unable to open test file");
    assert_eq!(pull().version, Some(3));

    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: "select 2;".into(),
            version: 4,
        })
        .expect("Unable to change test file");
    assert_eq!(pull().version, Some(4));

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "select 1;\nseect 2;".into(),
            version: 5,
        })
        .expect("Unable to open test file again");
    let reopened = pull();
    assert_eq!(reopened.version, Some(5));
    assert_eq!(
        workspace
            .get_file_content(crate::workspace::GetFileContentParams {
                generation: None,
                project_key,
                path: path.clone(),
            })
            .expect("Unable to get the file content"),
        "select 1;\nseect 2;"
    );
    let spans: Vec<_> = reopened
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.location().span)
        .collect();
    assert_eq!(spans, vec![Some(TextRange::new(10.into(), 18.into()))]);
}

#[pgls_test_utils::db_test]
async fn test_diagnostics(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"
      create table users (
          id serial primary key,
          name text not null
      );

      drop table non_existing_table;

      select 1;
    "#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 1, "Expected one diagnostic");

    let diagnostic = &diagnostics[0];

    assert_eq!(
        diagnostic.category().map(|c| c.name()),
        Some("lint/banDropTable")
    );

    assert_eq!(
        diagnostic.location().span,
        Some(TextRange::new(106.into(), 136.into()))
    );
}

#[test]
fn test_suppresses_multiline_alter_table_drop_column() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"ALTER TABLE users
    -- pgls-ignore banDropColumn
    DROP COLUMN deprecated_field;"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec!["banDropColumn".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert!(
        diagnostics.is_empty(),
        "Expected no diagnostics, got {diagnostics:#?}"
    );
}

#[test]
fn a_panic_while_the_workspace_is_locked_does_not_break_it() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _state = workspace.state.lock();
        panic!("a request panicked while it held the lock");
    }));
    assert!(panicked.is_err());

    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "alter table users drop column name;".into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec!["banDropColumn".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
}

/// The categories of the diagnostics of a migration file, sorted. Suppression errors have no
/// category.
fn migration_diagnostics(
    tool: MigrationTool,
    lint_down: Option<bool>,
    content: &str,
) -> Vec<String> {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(tool),
            lint_down,
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("20250301120000_migration.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let mut categories: Vec<String> = diagnostics
        .iter()
        .map(|d| d.category().map_or("", |c| c.name()).to_string())
        .collect();
    categories.sort();
    categories
}

const DBMATE_DROP_NAME: &str = r#"-- migrate:up
ALTER TABLE users DROP COLUMN name;

-- migrate:down
-- pgls-ignore banDropColumn
ALTER TABLE users DROP COLUMN email;
DROP TABLE users;
seect 1;
"#;

fn drops_and_errors(categories: Vec<String>) -> Vec<String> {
    categories
        .into_iter()
        .filter(|category| {
            category.starts_with("lint/banDrop") || category == "syntax" || category.is_empty()
        })
        .collect()
}

#[test]
fn lints_down_sections_by_default() {
    assert_eq!(
        drops_and_errors(migration_diagnostics(
            MigrationTool::Dbmate,
            None,
            DBMATE_DROP_NAME
        )),
        ["lint/banDropColumn", "lint/banDropTable", "syntax"]
    );
}

#[test]
fn skips_down_sections_without_lint_down() {
    // The syntax error is still reported, and the suppression isn't reported as unused.
    assert_eq!(
        drops_and_errors(migration_diagnostics(
            MigrationTool::Dbmate,
            Some(false),
            DBMATE_DROP_NAME
        )),
        ["lint/banDropColumn", "syntax"]
    );
}

#[test]
fn goose_sections_run_without_transaction() {
    let content = r#"-- +goose Up
CREATE INDEX CONCURRENTLY IF NOT EXISTS users_email_idx ON users (email);
CREATE INDEX CONCURRENTLY IF NOT EXISTS users_name_idx ON users (name);

-- +goose Down
DROP INDEX CONCURRENTLY IF EXISTS users_email_idx;
DROP INDEX CONCURRENTLY IF EXISTS users_name_idx;
"#;
    let in_transaction = |categories: Vec<String>| {
        categories
            .iter()
            .filter(|category| *category == "lint/banConcurrentIndexCreationInTransaction")
            .count()
    };

    // Both sections run in a transaction.
    assert_eq!(
        in_transaction(migration_diagnostics(MigrationTool::Goose, None, content)),
        4
    );
    let content = format!("-- +goose NO TRANSACTION\n{content}");
    assert_eq!(
        in_transaction(migration_diagnostics(MigrationTool::Goose, None, &content)),
        0
    );
}

/// Replaces the settings of the project with ones that only set `migrations.tool`.
fn set_tool(workspace: &WorkspaceServer, project_key: ProjectKey, tool: MigrationTool) {
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: PartialConfiguration {
                migrations: Some(PartialMigrationsConfiguration {
                    tool: Some(tool),
                    ..Default::default()
                }),
                ..Default::default()
            },
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: true,
        })
        .expect("Unable to update the settings");
}

/// The number of diagnostics of the open file at `path` about its section markers.
fn marker_diagnostics(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    path: &PgLSPath,
) -> usize {
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics
        .iter()
        .filter(|d| {
            d.category()
                .is_some_and(|c| c.name() == "migrations/sectionMarkers")
        })
        .count()
}

/// A file with a statement before the first dbmate marker.
const STATEMENT_BEFORE_DBMATE_MARKER: &str = "select 1;\n-- migrate:up\nselect 2;\n";

#[test]
fn the_migration_tool_follows_settings_changes() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("20250301120000_migration.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: STATEMENT_BEFORE_DBMATE_MARKER.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    assert_eq!(marker_diagnostics(&workspace, project_key, &path), 0);
    set_tool(&workspace, project_key, MigrationTool::Dbmate);
    assert_eq!(marker_diagnostics(&workspace, project_key, &path), 1);
    set_tool(&workspace, project_key, MigrationTool::Plain);
    assert_eq!(marker_diagnostics(&workspace, project_key, &path), 0);
}

/// The workspace folders change while a file is open, so that it belongs to a dbmate project in
/// a parent folder instead of a goose project.
#[test]
fn the_migration_tool_follows_the_project_of_an_open_file() {
    let workspace = WorkspaceServer::new();
    let register = |path: &str| {
        workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(PathBuf::from(path)),
                real_path: None,
            })
            .unwrap()
    };
    let goose = register("/repo/db");
    set_tool(&workspace, goose, MigrationTool::Goose);

    let markers = PgLSPath::new("/repo/db/20250301120000_markers.sql");
    // goose sends the statements of a `NO TRANSACTION` migration one by one, while dbmate sends
    // a section as one query, which runs in a transaction block with several statements.
    let indexes = PgLSPath::new("/repo/db/20250301120001_indexes.sql");
    let indexes_content = "-- +goose NO TRANSACTION\n-- +goose Up\n-- migrate:up transaction:false\ncreate index users_email_idx on users (email);\ncreate index users_name_idx on users (name);\n";
    for (path, content) in [
        (&markers, STATEMENT_BEFORE_DBMATE_MARKER),
        (&indexes, indexes_content),
    ] {
        workspace
            .open_file(OpenFileParams {
                project_key: goose,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
    }
    let fixed = |project_key| {
        workspace
            .fix_file(FixFileParams {
                generation: None,
                project_key,
                path: indexes.clone(),
                fix_file_mode: FixFileMode::SafeFixes,
                only: vec!["requireConcurrentIndexCreation".parse().unwrap()],
                skip: vec![],
            })
            .expect("Unable to fix file")
            .expect("the file is not ignored")
            .code
    };
    assert_eq!(marker_diagnostics(&workspace, goose, &markers), 0);
    assert_eq!(
        fixed(goose),
        "-- +goose NO TRANSACTION\n-- +goose Up\n-- migrate:up transaction:false\ncreate index concurrently users_email_idx on users (email);\ncreate index concurrently users_name_idx on users (name);\n"
    );

    // Like `workspace/didChangeWorkspaceFolders`, which replaces the folder by its parent.
    workspace
        .unregister_project_folder(UnregisterProjectFolderParams {
            path: PgLSPath::new("/repo/db"),
        })
        .unwrap();
    let dbmate = register("/repo");
    set_tool(&workspace, dbmate, MigrationTool::Dbmate);
    assert_eq!(
        workspace
            .find_project(FindProjectParams {
                path: markers.clone(),
            })
            .unwrap(),
        Some(dbmate)
    );

    assert_eq!(marker_diagnostics(&workspace, dbmate, &markers), 1);
    assert_eq!(fixed(dbmate), indexes_content);

    // An edit keeps the tool of the new project.
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key: dbmate,
            path: markers.clone(),
            content: STATEMENT_BEFORE_DBMATE_MARKER.into(),
            version: 2,
        })
        .expect("Unable to change test file");
    assert_eq!(marker_diagnostics(&workspace, dbmate, &markers), 1);
}

#[test]
fn test_removed_suppression_suppresses_nothing_and_is_an_error() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"-- pgls-ignore lint/safety/banDropColumn
ALTER TABLE users DROP COLUMN deprecated_field;"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert!(
        diagnostics
            .iter()
            .any(|d| d.category().map(|c| c.name()) == Some("lint/banDropColumn")),
        "{diagnostics:#?}"
    );
    assert!(
        diagnostics.iter().any(|d| d.severity() == Severity::Error
            && d.description_text().contains("Use `banDropColumn` instead")),
        "{diagnostics:#?}"
    );
}

/// Code written for plpgsql_check turns its checks off with pragmas and in-comment options,
/// which suppress the rules that port them: `noUnreachableCode` ports one of its extra warnings.
/// A pragma holds to the end of its list of statements, and a `pgls-ignore` in its scope still
/// counts as used. Without a database, so that the result doesn't depend on whether it has the
/// plpgsql_check extension, which defines `plpgsql_check_pragma`.
#[test]
fn plpgsql_check_pragmas_suppress_the_rules_that_port_its_checks() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"create function off_to_the_end() returns int language plpgsql as $$
begin
  perform plpgsql_check_pragma('disable:extra_warnings');
  return 1;
  raise notice 'suppressed 1';
end $$;

create function ends_with_its_block() returns int language plpgsql as $$
begin
  begin
    perform 'PRAGMA:disable:check';
    return 1;
    raise notice 'suppressed 2';
  end;
  raise notice 'reported 1';
end $$;

create function other_classes_and_unknown_pragmas() returns int language plpgsql as $$
begin
  perform plpgsql_check_pragma('disable:performance_warnings', 'disable:unknown');
  return 1;
  raise notice 'reported 2';
end $$;

create function enabled_again() returns int language plpgsql as $$
begin
  perform plpgsql_check_pragma('disable:check');
  perform plpgsql_check_pragma('enable:check');
  return 1;
  raise notice 'reported 3';
end $$;

create function in_comment_options() returns int language plpgsql as $$
begin
  -- @plpgsql_check_options: extra_warnings = false
  return 1;
  raise notice 'suppressed 3';
end $$;

create function with_an_ignore() returns int language plpgsql as $$
begin
  perform plpgsql_check_pragma('disable:extra_warnings');
  return 1;
  -- pgls-ignore noUnreachableCode
  raise notice 'suppressed 4';
end $$;
"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec!["noUnreachableCode".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let reported: Vec<&str> = diagnostics
        .iter()
        .map(|diagnostic| {
            let span = diagnostic.location().span.expect("a span");
            content[span].trim()
        })
        .collect();
    assert_eq!(
        reported,
        [
            "raise notice 'reported 1';",
            "raise notice 'reported 2';",
            "raise notice 'reported 3';",
        ],
        "{diagnostics:#?}"
    );
}

/// plpgsql_check's `disable:extra_security_warnings` turns off its `unqualified-*` checks, so it
/// suppresses the rules that require schemas and column qualifiers after it in a body.
#[test]
fn plpgsql_check_pragmas_suppress_the_qualification_rules() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"create function public.f() returns integer language plpgsql as $$
begin
  perform 'reported'::text, abs(1), c.relname = 'a', relid from pg_class c;
  perform plpgsql_check_pragma('disable:extra_security_warnings');
  perform 'suppressed'::text, abs(1), c.relname = 'a', relid from pg_class c;
  return 1;
end $$;
"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: [
                "requireTypeSchema",
                "requireFunctionSchema",
                "requireOperatorSchema",
                "requireColumnQualifier",
                "requireRelationSchema",
            ]
            .map(|rule| rule.parse().unwrap())
            .to_vec(),
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let suppressed = content.find("perform plpgsql_check_pragma").unwrap();
    let mut reported: Vec<(&str, bool)> = diagnostics
        .iter()
        .map(|diagnostic| {
            let span = diagnostic.location().span.expect("a span");
            let category = diagnostic.category().expect("a category").name();
            (category, usize::from(span.start()) > suppressed)
        })
        .collect();
    reported.sort_unstable();
    assert_eq!(
        reported,
        [
            ("lint/requireColumnQualifier", false),
            ("lint/requireFunctionSchema", false),
            ("lint/requireOperatorSchema", false),
            ("lint/requireRelationSchema", false),
            ("lint/requireTypeSchema", false),
        ],
        "{diagnostics:#?}"
    );
}

/// A database that refuses connections is backed off: the pulls during the backoff report the
/// static diagnostics without connecting, and the first one after it connects again. The
/// workspace's clock only moves when the test moves it, so the backoff ends exactly then.
#[test]
fn test_unreachable_database_diagnostics_keep_static_results_and_back_off() {
    // A port that refuses connections.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            connection_string: Some(format!(
                "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
            )),
            // Windows takes about 2 seconds to report a refused connection.
            conn_timeout_secs: Some(30),
            ..Default::default()
        }),
        ..Default::default()
    });
    let clock = Clock::default();
    let backoff = BackoffDurations::default();
    let workspace = WorkspaceServer::with_clock(backoff, clock.clone());
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: None,
            real_path: None,
        })
        .unwrap();
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: conf,
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .unwrap();
    let key = ConnectionKey::from(&workspace.settings().get_settings(project_key).unwrap().db);

    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "drop table non_existing_table;".into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let pull_diagnostics = || {
        let diagnostics = workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics;
        assert!(
            diagnostics.iter().any(|d| d
                .category()
                .is_some_and(|c| c.name() == "lint/banDropTable")),
            "Expected static lint diagnostics even when database is unreachable"
        );
    };
    // Whether the connection is backed off at `at`.
    let backed_off = |at: Duration| {
        matches!(
            workspace.state.lock().catalog(&key, at),
            CatalogStatus::Unavailable(_)
        )
    };
    let tick = Duration::from_millis(1);

    pull_diagnostics();
    assert!(backed_off(backoff.refused - tick));
    assert!(!backed_off(backoff.refused));
    // A pull during the backoff doesn't connect: a failure would back it off longer.
    clock.advance(backoff.refused - tick);
    pull_diagnostics();
    assert!(!backed_off(backoff.refused));

    // The first pull after it connects again, is refused again, and waits as long.
    clock.advance(tick);
    pull_diagnostics();
    let retry_at = 2 * backoff.refused;
    assert!(backed_off(retry_at - tick));
    assert!(!backed_off(retry_at));
}

/// The check of the connection says when a database that refused it is tried again, also during
/// the backoff, so that the language server can check it again then.
#[test]
fn the_connection_check_says_when_a_backed_off_database_is_tried_again() {
    // A port that refuses connections.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            connection_string: Some(format!(
                "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
            )),
            conn_timeout_secs: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let initial = u64::try_from(BackoffDurations::default().initial.as_millis()).unwrap();
    for _ in 0..2 {
        let checked = workspace
            .check_database_connection(
                crate::features::diagnostics::CheckDatabaseConnectionParams {
                    project_key,
                    path: None,
                    paths: None,
                },
            )
            .unwrap();
        assert_eq!(checked.errors.len(), 1, "{checked:?}");
        assert!(
            checked
                .retry_after_ms
                .is_some_and(|retry| retry > 0 && retry <= initial),
            "{checked:?}"
        );
    }
}

/// A pull says when it couldn't use the database of its settings, so that the language server
/// checks the document again once the database is back. Without a database, it doesn't.
#[test]
fn a_pull_says_that_it_ran_without_the_database() {
    // A port that refuses connections.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pull = |db: PartialDatabaseConfiguration| {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(PartialConfiguration {
            db: Some(db),
            ..Default::default()
        });
        let (workspace, project_key) =
            get_test_workspace(Some(conf)).expect("Unable to create test workspace");
        let path = PgLSPath::new("test.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "select 1;".into(),
                version: 1,
            })
            .expect("Unable to open test file");
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path,
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
    };
    let unreachable = pull(PartialDatabaseConfiguration {
        connection_string: Some(format!(
            "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
        )),
        conn_timeout_secs: Some(1),
        ..Default::default()
    });
    assert!(unreachable.without_database);
    let disabled = pull(PartialDatabaseConfiguration {
        disable_connection: Some(true),
        ..Default::default()
    });
    assert!(!disabled.without_database);
}

#[pgls_test_utils::db_test]
async fn test_syntax_error(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"
      seect 1;
    "#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 1, "Expected one diagnostic");

    let diagnostic = &diagnostics[0];

    assert_eq!(diagnostic.category().map(|c| c.name()), Some("syntax"));

    assert_eq!(
        diagnostic.location().span,
        Some(TextRange::new(7.into(), 15.into()))
    );
}

#[tokio::test]
async fn named_parameter_normalization_preserves_syntax_diagnostic_offsets() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("named-parameter.sql");
    let content = "SELECT * FROM :very_long_schema.existing_table AS t seect 1;";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let syntax_diagnostic = diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "syntax")
        })
        .expect("Expected one syntax diagnostic");

    let expected_span = TextRange::new(0.into(), u32::try_from(content.len()).unwrap().into());
    assert_eq!(syntax_diagnostic.location().span, Some(expected_span));

    let qualifier_start = content
        .find(":very_long_schema")
        .expect("query contains the named qualifier");
    assert_ne!(
        syntax_diagnostic.location().span,
        Some(TextRange::new(
            u32::try_from(qualifier_start).unwrap().into(),
            u32::try_from(qualifier_start + ":very_long_schema".len())
                .unwrap()
                .into()
        ))
    );
}

/// A comment between two tokens the parser combines through lookahead (`U&"..." UESCAPE`,
/// `NOT IN`, `NOT BETWEEN`, `NULLS FIRST`, `WITH ORDINALITY`) used to break parsing in the
/// libpg_query 17 branch.
#[tokio::test]
async fn comments_between_lookahead_tokens_are_no_syntax_error() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("lookahead-comments.sql");
    let content = r#"select U&"d!0061t!+000061" /* c */ UESCAPE '!' from t;
select 1 where 1 not /* c */ in (2);
select 1 where 1 not /* c */ between 0 and 2;
select * from t order by a nulls /* c */ first;
select * from unnest(array[1]) with -- c
ordinality;
"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let syntax_errors = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "syntax")
        })
        .map(|diagnostic| diagnostic.location().span)
        .collect::<Vec<_>>();
    assert_eq!(syntax_errors, vec![]);
}

#[tokio::test]
async fn format_preserves_named_parameters() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("named-parameter-format.sql");
    let content = "SELECT x FROM :raw_data.t WHERE t.a = :'agen_code' AND t.b = :var_date;";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let result = workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path,
            range: None,
        })
        .expect("Unable to format file");

    assert!(result.formatted.contains(":raw_data.t"));
    assert!(result.formatted.contains(":'agen_code'"));
    assert!(result.formatted.contains(":var_date"));
    assert!(!result.formatted.contains("$1"));
}

/// A statement holds no COPY data. After a `select (` that isn't closed, the `;` after
/// `select 1` ends no statement for psql, so the COPY reads none, also before a `\.` line in a
/// string: the function parses with its psql variable, and is formatted with it.
#[tokio::test]
async fn a_statement_after_an_unclosed_parenthesis_holds_no_copy_data() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("copy-in-function-body.sql");
    let content = "select (\n\ncreate function f() returns void language sql begin atomic select 1; copy t from stdin;\nselect :x, '\n\\.\n'; end;\n";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;
    let syntax_errors = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "syntax")
        })
        .map(|diagnostic| diagnostic.location().span)
        .collect::<Vec<_>>();
    assert_eq!(
        syntax_errors,
        vec![Some(TextRange::new(0.into(), 8.into()))]
    );

    let result = workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path,
            range: None,
        })
        .expect("Unable to format file");
    assert_eq!(result.statements.len(), 1, "{:?}", result.diagnostics);
    assert!(result.statements[0].formatted.contains(":x"));
}

#[tokio::test]
async fn format_restores_psql_string_variables_and_defined_tests() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("psql-variables.sql");
    // The last statement joins the placeholder with the string on the next line, so it can't be
    // restored and is kept as written.
    let content = "copy t from :'fname';\nload :'lib';\ncreate function f() returns int as :'regresslib', 'f' language c;\nset x.y = :'v';\nselect * from :\"s\".t where :{?flag};\nselect :'a'\n' - next';\n";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;
    let syntax_errors = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "syntax")
        })
        .count();
    assert_eq!(syntax_errors, 0, "{diagnostics:?}");

    let result = workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path,
            range: None,
        })
        .expect("Unable to format file");

    assert_eq!(
        result.formatted,
        "copy t from :'fname';\nload :'lib';\ncreate function f()\nreturns int\nlanguage c\nas :'regresslib', 'f';\nset x.y = :'v';\nselect * from :\"s\".t where :{?flag};\nselect :'a'\n' - next';\n"
    );
}

/// The owner of a database is a word or a string constant, and the identifier that stands in for
/// psql's `:pguser` is printed as the word. Found in Supabase's `_supabase.sql` by the corpus.
#[test]
fn format_restores_a_psql_variable_as_the_owner_of_a_database() {
    assert_eq!(
        format_content("CREATE DATABASE _supabase WITH OWNER :pguser;\n"),
        "create database _supabase with owner = :pguser;\n"
    );
}

/// psql writes `:"status"` as a quoted identifier, which stands in for it, so a name of the same
/// statement, like the column `status`, doesn't collide with it. Found in sqlfluff's
/// `psql_variable_bare.sql` by the corpus.
#[test]
fn format_restores_a_psql_identifier_variable_named_like_a_column() {
    assert_eq!(
        format_content("SELECT count(*) FROM foo WHERE status = :\"status\";\n"),
        "select count(*) from foo where status = :\"status\";\n"
    );
}

/// The printer dollar-quotes the body of a DO statement, also the string that stands in for psql's
/// `:'dobody'`. Found in libpg_query's `plpgsql_copy.sql` by the corpus.
#[test]
fn format_restores_a_psql_string_variable_that_the_printer_dollar_quotes() {
    assert_eq!(
        format_content("DO LANGUAGE plpgsql :'dobody';\n"),
        "do language plpgsql :'dobody';\n"
    );
}

/// A parameter that runs into the next one, like `$x:i`, is one name to psql. The conversion pads
/// `$x` with a space, `J.x $1`, which reads as a cast, and the formatter wrote
/// `cast(:i as j.$x)`. The statement stays as written. Found by the `formatter_roundtrip` fuzz
/// target.
#[test]
fn format_keeps_a_parameter_that_runs_into_the_next_one() {
    let content = "select J.$x:i;\n";
    assert_eq!(format_content(content), content);
}

/// Postgres reads `@a::int` as the prefix operator `@` applied to `a::int`, so formatting the
/// `@name` parameter's cast as `cast(@a as int)` would change what it runs.
#[test]
fn format_keeps_the_meaning_of_an_at_read_as_an_operator() {
    let content = "select json_populate_record(@ull::record, 'x');\nselect @a::int;\nSELECT * FROM\n  json_populate_record(@ull::record, '{\"x\": 776}') AS (x int, y int);\nselect  *  from t where id = @id;\n";

    let formatted = format_content(content);

    assert_eq!(parsed_statements(&formatted), parsed_statements(content));
    assert!(
        formatted.ends_with("select * from t where id = @id;\n"),
        "{formatted}"
    );
}

/// `@name` right after a keyword is the operator `@`, also in a SQL function body: as a
/// parameter, `left@n` would become the identifier `left$1`. `left` is a keyword, so the
/// statement doesn't parse and stays as written. Found by the `formatter_roundtrip` fuzz target.
#[test]
fn format_keeps_an_at_right_after_a_keyword() {
    let content = "select @e+left@n;\ncreate function n() language sql as $$select @e+left@n$$;\n";

    assert_eq!(
        format_content(content),
        "select @e+left@n;\ncreate function n()\nlanguage sql\nas $$select @e+left@n$$;\n"
    );
}

/// psql's `:f` right after a name runs into it, `T:f` is `t$1` once converted, which the printer
/// writes as the name `"t$1"`. The statement stays as written. Found by the `formatter_roundtrip`
/// fuzz target.
#[test]
fn format_keeps_a_parameter_that_runs_into_a_name() {
    for content in [
        "select 1 T:f;\n",
        "select +%c T:f;\n",
        "select 1 @ :text @ x:text;\n",
        "select 1 < $2 - $u;\n",
    ] {
        assert_eq!(format_content(content), content);
    }
}

/// `@name` right after an operator is part of it: Postgres reads `a@@b` as `a @@ b`. As a
/// parameter, `@select` made `a@@select` parse, as `a @ $1`, and the formatter wrote
/// `a @ @select`. Found by the `formatter_roundtrip` fuzz target.
#[test]
fn format_keeps_an_at_right_after_an_operator() {
    assert_eq!(
        format_content("select a@@b, 1+@j;\n"),
        "select a @@ b, 1 +@ j;\n"
    );
    let content = "select a@@select;\n";
    assert_eq!(format_content(content), content);
}

/// A file that isn't checked or formatted never comes back empty, which a caller could write.
#[test]
fn files_that_are_not_fixed_or_formatted_keep_their_text() {
    const TEXT: &str = "reindex   index my_index;\n";
    for (configuration, is_ignored) in [
        (r#"{ "files": { "ignore": ["a.sql"] } }"#, true),
        (r#"{ "files": { "include": ["b.sql"] } }"#, true),
        (
            r#"{ "linter": { "enabled": false }, "format": { "enabled": false } }"#,
            false,
        ),
        (
            r#"{ "linter": { "ignore": ["a.sql"] }, "format": { "ignore": ["a.sql"] } }"#,
            false,
        ),
        (r#"{ "files": { "maxSize": 5 } }"#, false),
    ] {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(serde_json::from_str(configuration).unwrap());
        let (workspace, project_key) = get_test_workspace(Some(conf)).unwrap();
        let path = PgLSPath::new("a.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: TEXT.into(),
                version: 1,
            })
            .unwrap();

        let fixed = workspace
            .fix_file(FixFileParams {
                generation: None,
                project_key,
                path: path.clone(),
                fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
                only: vec![],
                skip: vec![],
            })
            .unwrap();
        assert_eq!(
            fixed.map(|fixed| fixed.code),
            (!is_ignored).then(|| TEXT.to_string()),
            "{configuration}"
        );

        let is_open = workspace.document(&path).is_ok();
        assert!(is_open || is_ignored, "{configuration}");
        let formatting = workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key,
                path,
                range: None,
            })
            .unwrap();
        // The workspace only has the text of an open file.
        let expected = if is_open { TEXT } else { "" };
        assert_eq!(formatting.original, expected, "{configuration}");
        assert_eq!(formatting.formatted, expected, "{configuration}");
    }
}

#[tokio::test]
async fn correctly_ignores_files() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        files: Some(PartialFilesConfiguration {
            ignore: Some(StringSet::from_iter(["test.sql".to_string()])),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"
      seect 1;
    "#;

    let diagnostics_result =
        workspace.pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        });

    assert!(
        diagnostics_result
            .is_ok_and(|res| res.diagnostics.is_empty() && res.skipped_diagnostics == 0)
    );

    let close_file_result = workspace.close_file(crate::workspace::CloseFileParams {
        project_key,
        path: path.clone(),
    });

    assert!(close_file_result.is_ok());

    let execute_statement_result =
        workspace.execute_statement(crate::features::code_actions::ExecuteStatementParams {
            project_key,
            path: path.clone(),
            statement_id: StatementId::new(content),
        });

    assert!(execute_statement_result.is_ok_and(|res| res == ExecuteStatementResult::default()));
}

/// The diagnostics of `content`, opened as `test.sql` in `workspace`.
fn pull_diagnostics_of(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    content: &str,
) -> Vec<pgls_diagnostics::serde::Diagnostic> {
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics
}

/// A statement that is nested too deeply to be read is one statement with an information, and not
/// a syntax error, wherever it is.
#[test]
fn deeply_nested_statements_are_reported_as_not_checked() {
    let operands = format!("a{}", " || ', ' || a".repeat(30));
    let joins = (0..60)
        .map(|index| format!("\n  join t t{index} on true"))
        .collect::<String>();
    let unions = "\n\nunion all\n\nselect 1".repeat(100);
    let nested_ifs = format!("{}null;{}", "if a then ".repeat(60), " end if;".repeat(60));
    for (content, reported) in [
        (format!("select {operands} from t;"), None),
        (format!("select 1 from t{joins};"), None),
        (format!("select 1{unions};"), None),
        (format!("create view v as select {operands} from t;"), None),
        // Only the statement of the body that is too deep.
        (
            format!(
                "create function f() returns text language sql as $$ select 1; select {operands} from t; $$;"
            ),
            Some(format!("select {operands} from t;")),
        ),
        (
            format!(
                "create function f(a text) returns text language plpgsql as $$begin return {operands}; end$$;"
            ),
            Some(operands.clone()),
        ),
        (
            format!(
                "create function f(a bool) returns void language plpgsql as $$begin {nested_ifs} end$$;"
            ),
            Some(format!("begin {nested_ifs} end")),
        ),
    ] {
        let (workspace, project_key) = get_offline_test_workspace("{}");
        let diagnostics = pull_diagnostics_of(&workspace, project_key, &content);
        let [diagnostic] = diagnostics.as_slice() else {
            panic!("expected one diagnostic: {diagnostics:#?}\n{content}");
        };
        assert_eq!(diagnostic.severity(), Severity::Information, "{content}");
        assert_eq!(diagnostic.category().map(|c| c.name()), Some("check"));
        let span = diagnostic.location().span.expect("a span");
        assert_eq!(&content[span], reported.as_deref().unwrap_or(&content));
    }
}

/// Syntax errors next to a statement that is nested too deeply stay errors, also in one that is as
/// deep.
#[test]
fn syntax_errors_next_to_deeply_nested_statements_stay_errors() {
    let (workspace, project_key) = get_offline_test_workspace("{}");
    let deep = format!("select 1{}", " + 1".repeat(60));
    let content = format!("{deep};\nselect from where;\n{deep} +;\n");
    let severities = pull_diagnostics_of(&workspace, project_key, &content)
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.category().map(|c| c.name()),
                diagnostic.severity(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        severities,
        [
            (Some("check"), Severity::Information),
            (Some("syntax"), Severity::Error),
            (Some("syntax"), Severity::Error),
        ]
    );
}

/// A trigger function is checked without a trigger.
#[test]
fn test_plpgsql_syntax_error_of_a_trigger_function() {
    let (workspace, project_key) = get_offline_test_workspace("{}");
    let content = r#"
        CREATE OR REPLACE FUNCTION public.f1()
        RETURNS trigger
        LANGUAGE plpgsql
        AS $function$
        BEGIN
            retrun new;
        END;
        $function$;
    "#;

    let diagnostics = pull_diagnostics_of(&workspace, project_key, content);

    assert_eq!(diagnostics.len(), 1, "Expected one diagnostic");
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.category().map(|c| c.name()), Some("syntax"));
    let span = diagnostic.location().span.expect("Expected a span");
    assert_eq!(&content[span], "retrun");
}

/// With several functions and broken statements, each function and each statement has its own
/// syntax error.
#[test]
fn test_plpgsql_syntax_errors_of_several_functions() {
    let (workspace, project_key) = get_offline_test_workspace("{}");
    let function = |name: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION public.{name}()\nRETURNS void\nLANGUAGE plpgsql\nAS $function$\ndecare r text;\nBEGIN\nEND;\n$function$;\n"
        )
    };
    let content = format!(
        "selec 1;\n{}selec 2;\n{}selec 3;\n",
        function("f1"),
        function("f2")
    );

    let diagnostics = pull_diagnostics_of(&workspace, project_key, &content);

    let mut texts: Vec<(&str, &str)> = diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.category().map_or("", |c| c.name()),
                &content[diagnostic.location().span.expect("Expected a span")],
            )
        })
        .collect();
    texts.sort_unstable();
    assert_eq!(
        texts,
        [
            ("syntax", "decare"),
            ("syntax", "decare"),
            ("syntax", "selec 1;"),
            ("syntax", "selec 2;"),
            ("syntax", "selec 3;"),
        ]
    );
}

/// A syntax error of the body of a `DO` block is at its token, like that of a function, also in
/// a body with escaped quotes.
#[test]
fn test_plpgsql_syntax_errors_of_do_blocks() {
    for (content, near) in [
        ("do $$\nbegin\n  retrun;\nend $$;\n", "retrun"),
        (
            "select 1;\ndo 'begin\n  raise notice ''x'' ''y'';\nend';\n",
            "''y''",
        ),
        (
            "do language plpgsql $$\ndecare r text;\nbegin\nend $$;\n",
            "decare",
        ),
        // Postgres reads `r` as a record. The error names no token, so it covers the body.
        (
            "do $$ declare r record; x int; begin select 1, 2 into r, x; end $$;\n",
            " declare r record; x int; begin select 1, 2 into r, x; end ",
        ),
    ] {
        let (workspace, project_key) = get_offline_test_workspace("{}");
        let diagnostics = pull_diagnostics_of(&workspace, project_key, content);

        assert_eq!(diagnostics.len(), 1, "{content}: {diagnostics:?}");
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.category().map(|c| c.name()), Some("syntax"));
        let span = diagnostic.location().span.expect("Expected a span");
        assert_eq!(&content[span], near, "{content}");
    }
}

/// A valid `DO` block has no diagnostic, nor has one whose error libpg_query raises only
/// because it compiles without a catalog, like a variable of a type it doesn't know in an
/// `INTO` list, which it reads as a record.
#[test]
fn test_do_blocks_without_syntax_errors() {
    for content in [
        "do $$\ndeclare\n  n int := 1;\nbegin\n  raise notice '%', n;\nend $$;\n",
        "do $$ declare m mood; x int; begin select 'sad', 1 into m, x; end $$;\n",
        "do $$ declare u auth.users; begin u.id := 1; raise notice '%', u.id; end $$;\n",
    ] {
        let (workspace, project_key) = get_offline_test_workspace("{}");
        let diagnostics = pull_diagnostics_of(&workspace, project_key, content);

        assert!(diagnostics.is_empty(), "{content}: {diagnostics:?}");
    }
}

#[pgls_test_utils::db_test]
async fn test_plpgsql_assign_composite_types(test_db: PgPool) {
    let conf = PartialConfiguration::init();

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let setup_sql = r"
        create table if not exists _fetch_cycle_continuation_data (
            next_id bigint,
            next_state jsonb null default '{}'::jsonb
            constraint abstract_no_data check(false) no inherit
        );
    ";
    test_db.execute(setup_sql).await.expect("setup sql failed");

    let content = r#"
        create or replace function continue_fetch_cycle_prototype ()
        returns _fetch_cycle_continuation_data language plpgsql as $prototype$
        declare
            result _fetch_cycle_continuation_data := null;
        begin
            result.next_id := 0;
            result.next_state := '{}'::jsonb;

            return result;
        end;
        $prototype$
    "#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 0, "Expected no diagnostic");
}

#[pgls_test_utils::db_test]
async fn test_positional_params(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let setup_sql = r"
      create table users (
          id serial primary key,
          name text not null,
          email text not null
      );
    ";
    test_db.execute(setup_sql).await.expect("setup sql failed");

    // psql fills in the string of `:'four'`, so the statement isn't typechecked with its
    // placeholder, which isn't an integer.
    let content = r#"select * from users where id = @one and name = :two and email = :three;
select * from users where id = :'four';"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 0, "Expected no diagnostic");
}

#[pgls_test_utils::db_test]
async fn test_disable_typecheck(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let setup_sql = r"
      create table users (
          id serial primary key,
          email text not null
      );
    ";
    test_db.execute(setup_sql).await.expect("setup sql failed");

    let content = r#"select name from users where id = 1;"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(
        diagnostics.iter().filter(|d| is_typecheck(d)).count(),
        1,
        "Expected one typecheck diagnostic"
    );

    let _ = workspace.update_settings(UpdateSettingsParams {
        project_key,
        configuration: PartialConfiguration {
            typecheck: Some(PartialTypecheckConfiguration {
                enabled: Some(false),
            }),
            ..Default::default()
        },
        gitignore_matches: vec![],
        vcs_base_path: None,
        workspace_directory: None,
        replace: false,
    });

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(
        diagnostics.iter().filter(|d| is_typecheck(d)).count(),
        0,
        "Expected no typecheck diagnostic"
    );
}

#[pgls_test_utils::db_test]
async fn test_create_as_typecheck_diagnostic_offsets(test_db: PgPool) {
    test_db
        .execute("CREATE TABLE public.t (a INT);")
        .await
        .expect("setup sql failed");

    let options = test_db.connect_options();
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some(options.get_host().to_string()),
            port: Some(options.get_port()),
            database: Some(options.get_database().unwrap().to_string()),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "SELECT 1;\nCREATE VIEW v1 AS SELECT t.nope FROM t;";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let typecheck_diagnostics = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "lint/unknownColumn")
        })
        .collect::<Vec<_>>();

    assert_eq!(
        typecheck_diagnostics.len(),
        1,
        "Expected one unknownColumn diagnostic, got {diagnostics:#?}"
    );

    let expected_start = content.find("t.nope").expect("missing test identifier");
    let expected_span = TextRange::new(
        u32::try_from(expected_start).unwrap().into(),
        u32::try_from(expected_start + "t.nope".len())
            .unwrap()
            .into(),
    );

    assert_eq!(
        typecheck_diagnostics[0].location().span,
        Some(expected_span)
    );
}

#[pgls_test_utils::db_test]
async fn named_identifier_params_skip_only_affected_typecheck(test_db: PgPool) {
    let connect_options = test_db.connect_options();
    let host = connect_options.get_host().to_string();
    let port = connect_options.get_port();
    let database = connect_options
        .get_database()
        .expect("test database must have a name")
        .to_string();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some(host),
            port: Some(port),
            database: Some(database),
            ..Default::default()
        }),
        ..Default::default()
    });

    test_db
        .execute("CREATE TABLE named_parameter_typecheck_users (id integer PRIMARY KEY);")
        .await
        .expect("test table setup must succeed");

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("named-identifier-parameter.sql");
    let content = r#"
SELECT * FROM :raw_data.documents;
SELECT missing_column FROM named_parameter_typecheck_users;
"#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    let typecheck_diagnostics = diagnostics
        .iter()
        .filter(|diagnostic| is_typecheck(diagnostic))
        .collect::<Vec<_>>();

    assert_eq!(
        typecheck_diagnostics.len(),
        1,
        "only the second statement should produce a typecheck diagnostic: {diagnostics:#?}"
    );

    let missing_column_start = content
        .find("missing_column")
        .expect("test SQL contains the invalid column");
    let missing_column_end = missing_column_start + "missing_column".len();
    assert_eq!(
        typecheck_diagnostics[0].location().span,
        Some(TextRange::new(
            u32::try_from(missing_column_start).unwrap().into(),
            u32::try_from(missing_column_end).unwrap().into(),
        ))
    );
}

/// The typecheck diagnostics of `content`, checked against `test_db`.
fn typecheck_diagnostics(
    test_db: &PgPool,
    content: &str,
) -> Vec<pgls_diagnostics::serde::Diagnostic> {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics
        .into_iter()
        .filter(is_typecheck)
        .collect()
}

/// A call to a database function whose body may change the catalog, like one that creates a
/// table, taints the catalog: the statements after it may use what the function created. Calls
/// to built-in functions and to functions that only change rows don't.
#[pgls_test_utils::db_test]
async fn calls_to_database_functions_that_change_the_catalog_taint_it(test_db: PgPool) {
    test_db
        .execute(
            "create function create_tables() returns void language plpgsql as $$
            begin
              create table made_by_function (id int);
            end $$;
            create function create_tables_sql() returns void language sql as $$
              create table made_by_sql_function (id int);
            $$;
            create function calls_create_tables() returns void language sql as $$
              select create_tables();
            $$;
            create table logged (id int);
            create function log_row() returns void language plpgsql as $$
            begin
              insert into logged values (1);
            end $$;
            create function stable_ddl() returns void language plpgsql stable as $$
            begin
              create table made_by_stable (id int);
            end $$;
            create function next_id() returns int language plpgsql as $$
            begin
              create table made_by_next_id (id int);
              return 1;
            end $$;",
        )
        .await
        .expect("test function setup must succeed");

    let unknown_relations = |content: &str| {
        typecheck_diagnostics(&test_db, content)
            .into_iter()
            .filter_map(|diagnostic| diagnostic.category().map(|category| category.name()))
            .filter(|name| *name == "lint/unknownRelation")
            .count()
    };
    assert_eq!(
        unknown_relations("select create_tables();\nselect * from made_by_function;"),
        0
    );
    assert_eq!(
        unknown_relations(
            "do $$ begin perform create_tables(); end $$;\nselect * from made_by_function;"
        ),
        0
    );
    assert_eq!(
        unknown_relations("select create_tables_sql();\nselect * from made_by_sql_function;"),
        0
    );
    assert_eq!(
        unknown_relations("select calls_create_tables();\nselect * from made_by_function;"),
        0
    );
    assert_eq!(
        unknown_relations("select log_row();\nselect * from made_by_function;"),
        1
    );
    assert_eq!(
        unknown_relations("select now();\nselect * from made_by_function;"),
        1
    );

    // Postgres runs a stable function read-only, so it rejects its DDL.
    let error = test_db
        .execute("select stable_ddl()")
        .await
        .expect_err("Postgres rejects DDL in a stable function")
        .to_string();
    assert!(
        error.contains("is not allowed in a non-volatile function"),
        "{error}"
    );
    assert_eq!(
        unknown_relations("select stable_ddl();\nselect * from made_by_stable;"),
        1
    );
    // Creating a table doesn't call the function of its default.
    assert_eq!(
        unknown_relations(
            "create table ids (id int default next_id());\nselect * from made_by_next_id;"
        ),
        1
    );
    assert_eq!(
        unknown_relations("select next_id();\nselect * from made_by_next_id;"),
        0
    );
}

/// Postgres treats non-ASCII characters as letters in identifiers, so diagnostics and hover
/// cover the whole name.
#[pgls_test_utils::db_test]
async fn non_ascii_names_get_whole_spans(test_db: PgPool) {
    let content = "create table café (id int);\nselect a.größe from café a;\n";
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    let span = diagnostics[0].location().span.expect("a span");
    assert_eq!(&content[span], "a.größe");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "create table café (größe int);\ncreate table tee (größe int);\n\
        select a.größe from café a, tee b;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    // On the `ß`, after the first non-ASCII character. Without the resolved reference, hover
    // shows the columns of both tables.
    let position = content.find("ße from").unwrap();
    let blocks = workspace
        .on_hover(OnHoverParams {
            generation: None,
            project_key,
            path: path.clone(),
            position: u32::try_from(position).unwrap().into(),
        })
        .expect("Unable to hover")
        .markdown_blocks;
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.café.größe"), "{blocks:?}");
}

/// The snapshot has no sizes: hover looks up the size of the table or schema it shows in the
/// database. A table that only the file creates has none.
#[pgls_test_utils::db_test]
async fn hover_looks_up_sizes(test_db: PgPool) {
    test_db
        .execute(
            "create schema sized; create table sized.t (id int primary key, v text); \
             insert into sized.t select i, repeat('x', 100) from generate_series(1, 1000) i;",
        )
        .await
        .expect("setup");
    let schema_size: String = sqlx::query_scalar(
        "select pg_size_pretty(sum(pg_total_relation_size(c.oid))) from pg_class c \
         where c.relnamespace = 'sized'::regnamespace and c.relkind in ('r', 'i', 'm')",
    )
    .fetch_one(&test_db)
    .await
    .expect("schema size");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content =
        "create table sized.new (id int);\nselect * from sized.t;\nselect * from sized.new;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let position = content.find(needle).unwrap();
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(position).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    let table = hover("t;");
    assert_eq!(table.len(), 1, "{table:?}");
    // The size of the table with its index and TOAST, about 200 kB.
    assert!(table[0].contains(" dead rows, "), "{table:?}");
    assert!(table[0].ends_with(" kB  \n```"), "{table:?}");
    // Again from the cache.
    assert_eq!(hover("t;"), table);

    let schema = hover("sized.t");
    assert_eq!(schema.len(), 1, "{schema:?}");
    assert!(
        schema[0].contains(&format!("~{schema_size}, 1 tables")),
        "{schema:?}"
    );

    let created = hover("new;\n");
    assert_eq!(created.len(), 1, "{created:?}");
    assert!(created[0].ends_with("dead rows  \n```"), "{created:?}");
}

/// A workspace on `test_db` with `locked_max` tables `held.t_<n>` and a table `free.t`, and its
/// file, which selects from each: `held.t_<n>` on line `n`, `free.t` on line 0.
fn workspace_over_lockable_tables(
    test_db: &PgPool,
    locked_max: u32,
) -> (WorkspaceServer, impl Fn(&WorkspaceServer, u32) -> String) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: test_db.connect_options().get_database().map(str::to_string),
            conn_timeout_secs: Some(2),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let mut content = "select * from free.t;\n".to_string();
    let mut positions = vec![content.find("t;").unwrap()];
    for n in 1..=locked_max {
        content.push_str("select * from held.");
        positions.push(content.len());
        content.push_str(&format!("t_{n};\n"));
    }
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content,
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = move |workspace: &WorkspaceServer, line: u32| {
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(positions[line as usize]).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
            .join("\n")
    };
    (workspace, hover)
}

/// Creates the tables of [`workspace_over_lockable_tables`].
async fn create_lockable_tables(test_db: &PgPool, locked_max: u32) {
    let setup = format!(
        "create schema free; create schema held; \
         create table free.t as select 1 as id; \
         do $$ begin for n in 1..{locked_max} loop \
         execute format('create table held.t_%s (id int)', n); end loop; end $$;"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(setup))
        .execute(test_db)
        .await
        .expect("setup");
}

/// Locks `held.t_1` to `held.t_<locked_max>` like an open migration.
async fn lock_tables(
    test_db: &PgPool,
    locked_max: u32,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut migration = test_db.begin().await.expect("begin");
    for n in 1..=locked_max {
        let lock = format!("alter table held.t_{n} add column added int");
        sqlx::raw_sql(sqlx::AssertSqlSafe(lock))
            .execute(&mut *migration)
            .await
            .expect("lock");
    }
    migration
}

/// The lookup of the size of a table that a migration has locked gives its connection back, so
/// more of them than the pool has connections leave one for the size of another table.
#[pgls_test_utils::db_test]
async fn hovers_over_locked_tables_leave_a_connection_for_other_sizes(test_db: PgPool) {
    let locked_max = super::database::POOL_CONNECTIONS_MAX + 1;
    create_lockable_tables(&test_db, locked_max).await;
    let (workspace, hover) = workspace_over_lockable_tables(&test_db, locked_max);
    let migration = lock_tables(&test_db, locked_max).await;

    for n in 1..=locked_max {
        let locked = hover(&workspace, n);
        assert!(locked.ends_with("dead rows  \n```"), "{locked}");
    }
    let free = hover(&workspace, 0);
    assert!(free.contains(" dead rows, "), "{free}");
    migration.rollback().await.expect("rollback");
}

/// As above, for a reload of the schema.
#[pgls_test_utils::db_test]
async fn hovers_over_locked_tables_leave_connections_for_a_reload(test_db: PgPool) {
    use crate::workspace::{InvalidateSnapshotParams, SnapshotScope};

    let locked_max = super::database::POOL_CONNECTIONS_MAX + 1;
    create_lockable_tables(&test_db, locked_max).await;
    let (workspace, hover) = workspace_over_lockable_tables(&test_db, locked_max);
    let migration = lock_tables(&test_db, locked_max).await;

    for n in 1..=locked_max {
        hover(&workspace, n);
    }
    test_db
        .execute("alter table free.t add column added_meanwhile int")
        .await
        .expect("alter");
    workspace
        .invalidate_snapshot(InvalidateSnapshotParams {
            scope: SnapshotScope::All,
        })
        .expect("invalidate");
    let free = hover(&workspace, 0);
    assert!(free.contains("added_meanwhile"), "{free}");
    migration.rollback().await.expect("rollback");
}

/// GitHub issue #835: `RETURNS TABLE` columns are not parameters of the body, and `r.received_at`
/// is a column of `r` even if an output column has the same name.
#[pgls_test_utils::db_test]
async fn sql_function_output_columns_are_not_parameters(test_db: PgPool) {
    test_db
        .execute("CREATE TABLE ev (id bigint PRIMARY KEY, received_at timestamptz NOT NULL);")
        .await
        .expect("test table setup must succeed");

    let content = r#"
CREATE OR REPLACE FUNCTION next_after(p_above bigint) RETURNS TABLE(id bigint, received_at timestamptz)
    LANGUAGE sql STABLE
    AS $$
    SELECT r.id, r.received_at
    FROM   ev r
    WHERE  r.id > p_above
    ORDER  BY r.received_at, r.id
    LIMIT  1
$$;
"#;
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    // A type error involving the input parameter is still reported.
    let content = r#"
CREATE OR REPLACE FUNCTION next_after(p_above bigint) RETURNS TABLE(id bigint, received_at timestamptz)
    LANGUAGE sql STABLE
    AS $$
    SELECT r.id, r.received_at
    FROM   ev r
    WHERE  r.received_at > p_above
    ORDER  BY r.received_at, r.id
    LIMIT  1
$$;
"#;
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    let message = diagnostics[0].description_text();
    assert!(
        message.contains("timestamp with time zone > bigint"),
        "{message}"
    );

    // Output parameters are not in scope in the body.
    let diagnostics = typecheck_diagnostics(
        &test_db,
        "CREATE FUNCTION f(a int, OUT x int) LANGUAGE sql AS $$ SELECT x FROM ev $$;",
    );
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    let message = diagnostics[0].description_text();
    assert!(message.contains("Column x does not exist"), "{message}");
}

/// GitHub issue #856: parameters of a SQL function are resolved by the static typecheck rules,
/// not by EXPLAIN, which got array parameters and parameters in `extract(... from ...)` wrong.
#[pgls_test_utils::db_test]
async fn sql_function_bodies_are_not_explained(test_db: PgPool) {
    let content = r#"
create or replace function interval_to_ms_config(p_interval interval)
returns text
language sql
immutable
as $$
    select ceil(extract(epoch from p_interval) * 1000)::bigint::text || 'ms'
$$;

create or replace function int_array_nonnegative_not_null(p_arr int[])
returns boolean
language sql
immutable
as $$
    select bool_and(x is not null and x >= 0)
    from unnest(p_arr) as x
$$;
"#;
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    // An unknown column of a database table is still reported, by the static rules.
    test_db
        .execute("CREATE TABLE fn_body_users (id integer PRIMARY KEY, email text);")
        .await
        .expect("test table setup must succeed");
    let diagnostics = typecheck_diagnostics(
        &test_db,
        "CREATE FUNCTION f(p_id int) RETURNS text LANGUAGE sql AS $$ SELECT emial FROM fn_body_users WHERE id = p_id $$;",
    );
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    assert_eq!(
        diagnostics[0].category().map(|category| category.name()),
        Some("lint/unknownColumn")
    );
}

#[pgls_test_utils::db_test]
async fn test_named_params(_test_db: PgPool) {
    let conf = PartialConfiguration::init();

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let content = r#"
SELECT
  1
FROM
  assessments AS a
WHERE
  a.id = $assessment_id
FOR NO KEY UPDATE;
    "#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.category().is_some_and(|c| c.name() == "syntax"))
            .count(),
        0,
        "Expected no syntax diagnostic"
    );
}

#[tokio::test]
async fn test_format_keeps_sql_function_body_intact() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content =
        "create function add(a int, b int) returns int as 'SELECT 424242+$1+$2;' language sql;";

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let result = workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: None,
        })
        .expect("Unable to pull formatting");

    assert_eq!(
        result.formatted.matches("424242").count(),
        1,
        "SQL function body should not be emitted as a second standalone statement:\n{}",
        result.formatted,
    );

    assert!(
        result.formatted.contains("select 424242 + $1 + $2;"),
        "SQL function body should be formatted inline:\n{}",
        result.formatted,
    );
}

#[tokio::test]
async fn plpgsql_bodies_are_formatted() {
    let content = "create function f(a int) returns int language plpgsql as $$\nbegin\nif a>0 then return a*2; end if;\nreturn 0;\nend $$;\ndo $$ begin perform f(1); end $$;\n";

    assert_eq!(
        format_content(content),
        "create function f(a int)\nreturns int\nlanguage plpgsql\nas $$\nbegin\n  if a > 0 then\n    return a * 2;\n  end if;\n  return 0;\nend;\n$$;\ndo $$\nbegin\n  perform f(1);\nend;\n$$;\n"
    );
}

/// A function with both a string body and a `RETURN` body, which Postgres rejects, is formatted
/// with its string as written: it isn't read as a PL/pgSQL body.
#[tokio::test]
async fn a_plpgsql_function_with_a_string_and_a_return_body_is_formatted() {
    let content =
        "create function f() returns int language plpgsql as ' begin return 1; end' return 1;\n";

    assert_eq!(
        format_content(content),
        "create function f()\nreturns int\nlanguage plpgsql\nas $$ begin return 1; end$$\nreturn 1;\n"
    );
}

/// A PL/pgSQL body that the formatter leaves as written gets an information that says why, and
/// the output stays the same. One that is formatted, or that `skipFnBodies` skips, gets none.
#[test]
fn plpgsql_bodies_left_as_written_say_why() {
    let formatter = r#"{ "format": { "enabled": true } }"#;
    let left_as_written =
        |reason: &str| vec![format!("The PL/pgSQL body is left as written: {reason}.")];
    for (configuration, content, diagnostics) in [
        (
            formatter,
            "create function f()\nreturns int\nlanguage plpgsql\nas $$\nbegin\n  -- the answer\n  return 42;\nend $$;\n",
            left_as_written(
                "the body has a comment outside an expression, which the formatter can't place yet",
            ),
        ),
        (
            formatter,
            "create function f(a int)\nreturns int\nlanguage plpgsql\nas $$\n#variable_conflict use_column\nbegin\n  return a;\nend $$;\n",
            left_as_written(
                "the body sets a compiler option, like `#variable_conflict`, which the formatter can't print yet",
            ),
        ),
        (
            formatter,
            "create function f(int)\nreturns int\nlanguage plpgsql\nas $$\ndeclare\n  a alias for $1;\nbegin\n  return a;\nend $$;\n",
            left_as_written(
                "the body has a declaration that the formatter can't print yet, like an `ALIAS`",
            ),
        ),
        (
            formatter,
            "do $$\nbegin\n  retrun 1;\nend $$;\n",
            left_as_written("the formatter can't compile the body"),
        ),
        (
            r#"{ "templating": { "syntax": "go-printf" }, "format": { "enabled": true } }"#,
            "create function f()\nreturns int\nlanguage plpgsql\nas $$\nbegin\n  return %d;\nend $$;\n",
            left_as_written(
                "the statement has template placeholders, which the formatter can't place in a PL/pgSQL body yet",
            ),
        ),
        (
            r#"{ "format": { "enabled": true, "skipFnBodies": true } }"#,
            "do $$ begin perform 1; end $$;\n",
            vec![],
        ),
        (formatter, "do $$\nbegin\n  perform 1;\nend;\n$$;\n", vec![]),
    ] {
        let file = TemplateFile::open(configuration, "test.sql", content);
        assert_eq!(file.formatted(), (content.to_string(), diagnostics));
    }
}

#[tokio::test]
async fn skip_fn_bodies_leaves_plpgsql_bodies_as_written() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            skip_fn_bodies: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "do $$ begin perform f(1); end $$;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let formatted = workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: None,
            generation: None,
        })
        .expect("Unable to pull formatting")
        .formatted;

    assert_eq!(formatted, "do $$ begin perform f(1); end $$;\n");
}

fn format_content(content: &str) -> String {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path,
            range: None,
        })
        .expect("Unable to pull formatting")
        .formatted
}

/// The normalized statements of `sql`, which parses as a whole.
fn parsed_statements(sql: &str) -> Vec<pgls_query::NodeEnum> {
    pgls_query::parse(sql)
        .expect("parses")
        .protobuf
        .stmts
        .into_iter()
        .filter_map(|raw| raw.stmt.and_then(|stmt| stmt.node))
        .map(|mut stmt| {
            pgls_pretty_print::normalize_ast(&mut stmt);
            stmt
        })
        .collect()
}

/// The elements of a `CREATE SCHEMA` are formatted in the schema, not as statements of their own
/// outside of it, also across blank lines.
#[tokio::test]
async fn test_format_keeps_schema_elements_in_the_schema() {
    for content in [
        "CREATE SCHEMA s CREATE TABLE t (a int);\nSELECT   1;\n",
        "CREATE SCHEMA s\n  CREATE UNIQUE INDEX i ON t (a)\n\n  CREATE VIEW v AS\n    SELECT a + 1 AS a FROM t\n\n  CREATE TABLE t (a serial);\nSELECT   1;\n",
    ] {
        let formatted = format_content(content);

        assert_eq!(
            parsed_statements(&formatted),
            parsed_statements(content),
            "{formatted}"
        );
    }
}

/// The `WITH (` of a `COPY` is no CTE.
#[tokio::test]
async fn test_format_statement_that_the_splitter_cuts_as_one() {
    let content = "SELECT   1;\nCOPY t TO stdout WITH (FORMAT csv);\nSELECT   2;\n";
    let formatted = format_content(content);

    assert_eq!(
        formatted,
        "select 1;\ncopy t to stdout with (format 'csv');\nselect 2;\n"
    );
    assert_eq!(parsed_statements(&formatted), parsed_statements(content));
}

/// A statement that a psql meta-command like `\gexec` ends gets no `;`: psql would run it at the
/// `;` and again at the command.
#[tokio::test]
async fn test_format_adds_no_semicolon_before_a_meta_command() {
    for (content, expected) in [
        (
            "SELECT format('create index on t(%I)', attname)\nFROM pg_attribute\n\\gexec\n",
            "select format('create index on t(%I)', attname) from pg_attribute\n\\gexec\n",
        ),
        (
            "SELECT   1 AS a\n\n\\g out.txt\nSELECT   2;\n",
            "select 1 as a\n\n\\g out.txt\nselect 2;\n",
        ),
        (
            "SELECT 'hello' AS var1 \\gset\nSELECT   :'var1';\n",
            "select 'hello' as var1 \\gset\nselect :'var1';\n",
        ),
        ("SELECT   1;\n\\gexec\n", "select 1;\n\\gexec\n"),
        ("SELECT   1 -- one\n\\gexec\n", "select 1 -- one\n\\gexec\n"),
        (
            "SELECT   1 /* one */ \\gset\n",
            "select 1 /* one */ \\gset\n",
        ),
    ] {
        assert_eq!(format_content(content), expected, "{content}");
    }
}

/// A statement without a `;` that the splitter ends at the next one, its recovery from a missing
/// `;`, is kept as written: Postgres reads the next statement as part of it, here the `SET` as an
/// option of the function, and a `;` would make it a `SET` of the session.
#[tokio::test]
async fn test_format_adds_no_semicolon_where_the_splitter_recovered_from_a_missing_one() {
    let content = "create function f() returns int language sql as 'select 1' -- comment;\n\nset work_mem = '64kB';\n";
    let formatted = format_content(content);

    assert_eq!(
        formatted,
        "create function f() returns int language sql as 'select 1' -- comment;\n\nset work_mem = '64kB';\n"
    );
    assert_eq!(parsed_statements(&formatted).len(), 1, "{formatted}");
    assert_eq!(parsed_statements(&formatted), parsed_statements(content));

    for (content, expected) in [
        ("select   1\n\nselect   2;\n", "select   1\n\nselect 2;\n"),
        // The last statement has nothing to run into, so it gets its `;`.
        ("select   1;\nselect   2\n", "select 1;\nselect 2;\n"),
    ] {
        assert_eq!(format_content(content), expected, "{content}");
    }
}

/// The `END` of a `CASE` in a `BEGIN ATOMIC` body was taken as the end of the body, and the real
/// `END` was formatted as `COMMIT`, see #1142.
#[tokio::test]
async fn test_format_keeps_end_of_begin_atomic_with_case() {
    let content = "CREATE FUNCTION f() RETURNS integer LANGUAGE sql
BEGIN ATOMIC
  SELECT CASE WHEN true THEN 1 ELSE 2 END;
END;
";
    let formatted = format_content(content);

    assert!(
        !formatted.to_lowercase().contains("commit"),
        "the end of the body became a statement:\n{formatted}"
    );
    let parsed = pgls_query::parse(&formatted).expect("the formatted file parses");
    assert_eq!(parsed.stmts().len(), 1, "{formatted}");
}

#[tokio::test]
async fn test_format_preserves_leading_comment() {
    let formatted = format_content("-- a header comment\nselect   1;");
    assert_eq!(formatted, "-- a header comment\nselect 1;");
}

#[tokio::test]
async fn test_format_preserves_trailing_comment() {
    let formatted = format_content("select   amount   from customers; -- selects amount");
    assert_eq!(formatted, "select amount from customers; -- selects amount");
}

#[tokio::test]
async fn test_format_preserves_between_statement_comment() {
    let formatted = format_content("select   1;\n\n-- in between\n\nselect   2;");
    assert_eq!(formatted, "select 1;\n\n-- in between\n\nselect 2;");
}

#[tokio::test]
async fn test_format_preserves_interior_comment() {
    let content = "SELECT\n-- pick the magic value\n1 AS a, 2 AS b FROM s.t;";
    let formatted = format_content(content);
    assert!(formatted.contains("-- pick the magic value"));
    assert_ne!(formatted, content, "the statement was reformatted");
}

#[tokio::test]
async fn test_format_with_trailing_comment_is_idempotent() {
    let first = format_content("SELECT * FROM t WHERE a = 1 -- condition\nAND b = 2;");
    let second = format_content(&first);

    assert!(first.contains("1 -- condition"));
    assert_eq!(first, second);
}

#[tokio::test]
async fn test_format_preserves_block_comment() {
    let content = "select 1 /* keep me */;";
    let formatted = format_content(content);
    assert!(formatted.contains("/* keep me */"));
}

#[tokio::test]
async fn test_format_preserves_comment_in_sql_function_body() {
    let content =
        "create function f() returns int as $$\n  select 1; -- inner comment\n$$ language sql;";
    let formatted = format_content(content);
    assert!(
        formatted.contains("-- inner comment"),
        "comment inside the function body should be preserved:\n{formatted}",
    );
}

#[tokio::test]
async fn test_format_normalizes_blank_lines_between_statements() {
    let formatted = format_content("\n\n\nselect   1;\n\n\n\nselect   2;\n\n\n");
    assert_eq!(formatted, "select 1;\n\nselect 2;\n");
}

#[tokio::test]
async fn test_format_keeps_comments_when_normalizing_blank_lines() {
    let formatted = format_content(
        "\n\n-- header\n\n\nselect 1; -- one\n\n\n-- about two\nselect 2;\n\n\n-- footer\n\n",
    );
    assert_eq!(
        formatted,
        "-- header\n\nselect 1; -- one\n\n-- about two\nselect 2;\n\n-- footer\n"
    );
}

/// Blank lines between statements collapse, but not inside a block comment there, whose text
/// stays as written, also an unterminated one. Found by the `formatter_roundtrip` fuzz target:
/// `create function _()as $:b/*` and three line breaks before `$$`.
#[tokio::test]
async fn test_format_keeps_blank_lines_inside_a_block_comment() {
    for content in [
        "select 1;\n\n/* a\n\n\n b */\nselect 2;\n",
        "select 1;\n/* a /* b */\n\n\n*/",
        "create function _()as $:b/*\n\n\n$$",
    ] {
        assert_eq!(format_content(content), content);
    }
}

#[tokio::test]
async fn test_format_keeps_statements_on_one_line_apart() {
    let formatted = format_content("select   1; select   2;");
    assert_eq!(formatted, "select 1; select 2;");
}

#[tokio::test]
async fn test_format_formats_plpgsql_body() {
    let content = "CREATE FUNCTION f() RETURNS boolean LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN true;\nEND\n$$;";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns boolean\nlanguage plpgsql\nas $$\nbegin\n  return true;\nend;\n$$;"
    );
    assert_eq!(format_content(&formatted), formatted);
}

#[tokio::test]
async fn test_format_keeps_formatted_sql_function_body_as_written() {
    let content = "create function f() returns int language sql as $body$\n  select 1;\n$body$;";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns int\nlanguage sql\nas $$\n  select 1;\n$$;"
    );
}

#[tokio::test]
async fn test_format_keeps_sql_function_body_with_several_statements_as_written() {
    let content = "create function f() returns int language sql as $$\n  insert into t values (1);\n  SELECT   1;\n$$;";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns int\nlanguage sql\nas $$\n  insert into t values (1);\n  SELECT   1;\n$$;"
    );
}

#[tokio::test]
async fn test_format_puts_reformatted_sql_function_body_on_its_own_lines() {
    let content = "create function f() returns int language sql as $body$SELECT   1$body$;";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns int\nlanguage sql\nas $$\nselect 1;\n$$;"
    );
    assert_eq!(format_content(&formatted), formatted);
}

#[tokio::test]
async fn test_format_sql_function_bodies_with_quotes_and_atomic_bodies() {
    let content = "create function f() returns text language sql as 'SELECT   ''a''';";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns text\nlanguage sql\nas $$\nselect 'a';\n$$;"
    );
    let content = "create function f(p int) returns int language sql begin atomic select p; select p + 1; end;";
    let formatted = format_content(content);
    assert_eq!(format_content(&formatted), formatted);
}

/// A `RETURN` body next to an `AS` string, which only execution rejects: the formatted `RETURN`
/// body doesn't go into the string. Found by the `formatter_roundtrip` fuzz target.
#[tokio::test]
async fn test_format_keeps_string_body_next_to_return_body() {
    let formatted = format_content("CREATE FUNCTION n()AS $$$$RETURN 3");
    assert_eq!(formatted, "create function n()\nas $$$$\nreturn 3;");
    assert_eq!(format_content(&formatted), formatted);
}

#[tokio::test]
async fn test_format_continued_string_body_is_idempotent() {
    // The two strings are one, `'select 1'`.
    let content = "create function f() returns int language sql as 'select   1'\n'';";
    let formatted = format_content(content);
    assert_eq!(
        formatted,
        "create function f()\nreturns int\nlanguage sql\nas $$\nselect 1;\n$$;"
    );
    assert_eq!(format_content(&formatted), formatted);
}

#[pgls_test_utils::db_test]
async fn test_cstyle_comments(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let content = r#"
        /*
         * a
         * multi-line
         * comment.
         */
        select 1; /* Another comment */
        -- A single line comment
        select 2; -- Another single line comment
    "#;

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;

    assert_eq!(diagnostics.len(), 0, "Expected no diagnostic");
}

#[pgls_test_utils::db_test]
async fn test_search_path_configuration(test_db: PgPool) {
    // Setup test schemas and functions
    let setup_sql = r#"
        create schema if not exists private;

        create or replace function private.get_user_id() returns integer as $$
            select 1;
        $$ language sql;
    "#;
    test_db.execute(setup_sql).await.expect("setup sql failed");

    let path_glob = PgLSPath::new("test_glob.sql");
    let file_content = r#"
        select get_user_id();  -- on private schema
    "#;

    // first check that the we get a valid typecheck
    let mut glob_conf = PartialConfiguration::init();
    glob_conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    // without glob
    {
        let (workspace, project_key) =
            get_test_workspace(Some(glob_conf.clone())).expect("Unable to create test workspace");

        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path_glob.clone(),
                content: file_content.into(),
                version: 1,
            })
            .expect("Unable to open test file");

        let diagnostics_glob = workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path_glob.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics;

        assert_eq!(
            diagnostics_glob.len(),
            1,
            "get_user_id() should not be found in search_path"
        );

        // yep, type error!
        assert_eq!(
            diagnostics_glob[0].category().map(|c| c.name()),
            Some("lint/unknownFunction")
        );
    }

    // adding the glob
    glob_conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            // Adding glob pattern to match the "private" schema
            search_path: Some(StringSet::from_iter(vec!["pr*".to_string()])),
            ..Default::default()
        }),
        ..Default::default()
    }); // checking with the pattern should yield no diagnostics

    {
        let (workspace, project_key) =
            get_test_workspace(Some(glob_conf.clone())).expect("Unable to create test workspace");

        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path_glob.clone(),
                content: file_content.into(),
                version: 1,
            })
            .expect("Unable to open test file");

        let diagnostics_glob = workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path_glob.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics;

        assert_eq!(
            diagnostics_glob.len(),
            0,
            "Glob pattern should put private schema in search path"
        );
    }
}

#[pgls_test_utils::db_test]
async fn test_multi_line_completions(test_db: PgPool) {
    let setup = r#"
        create schema auth;

        create table auth.users (
            id serial primary key,
            email text not null
        );
    "#;

    test_db.execute(setup).await.expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");

    let content = r#"
select * from auth.users;

select * from auth.|;

select * from auth.users;
    "#
    .trim();

    let position = content
        .find('|')
        .map(|idx| pgls_text_size::TextSize::new(idx as u32))
        .expect("Unable to find cursor position in test content");

    let sanitized_content = content.replace('|', "");

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: sanitized_content,
            version: 1,
        })
        .expect("Unable to open test file");

    let completions = workspace
        .get_completions(crate::features::completions::GetCompletionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            position,
        })
        .expect("Unable to request completions");

    assert_eq!(
        completions.items.len(),
        1,
        "Expected one completion response"
    );

    assert_eq!(
        completions.items[0].completion_text.as_ref().unwrap().range,
        TextRange::new(position, position),
        "Expected no syntax diagnostic"
    );
}

/// The columns of the table that the search path at the statement finds come first, whether it is
/// configured or set by a statement before it.
#[pgls_test_utils::db_test]
async fn completions_follow_the_search_path_at_the_statement(test_db: PgPool) {
    let setup: String = (0..60)
        .map(|n| format!("create schema t{n}; create table t{n}.orders (id int, note text);"))
        .collect();
    test_db.execute(sqlx::AssertSqlSafe(setup)).await.unwrap();

    let database = test_db.connect_options().get_database().map(str::to_owned);
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database,
            search_path: Some(StringSet::from_iter(["t7".to_owned()])),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "select  from orders;\nset search_path = t31;\nselect  from orders;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let first = content.find(" from").unwrap();
    let second = content.rfind(" from").unwrap();
    // The second request of a statement reads what the first one cached.
    for (offset, table) in [
        (first, "t7.orders"),
        (second, "t31.orders"),
        (second, "t31.orders"),
        (first, "t7.orders"),
    ] {
        let items = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: TextSize::new(offset as u32),
            })
            .expect("Unable to request completions")
            .items;
        let first: Vec<_> = items
            .iter()
            .take(2)
            .map(|item| (item.label.as_str(), item.description.as_str()))
            .collect();
        assert_eq!(first, [("id", table), ("note", table)], "at {offset}");
    }
}

#[pgls_test_utils::db_test]
async fn completions_after_the_end_of_an_unterminated_statement(test_db: PgPool) {
    test_db
        .execute("create table completed_table (id int);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    // The statement ends before the space, and the cursor is after it.
    let content = "select * from ";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let completions = workspace
        .get_completions(crate::features::completions::GetCompletionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            position: TextSize::of(content),
        })
        .expect("Unable to request completions");

    assert!(
        completions
            .items
            .iter()
            .any(|item| item.label == "completed_table"),
        "{:?}",
        completions.items
    );
}

#[pgls_test_utils::db_test]
async fn completions_offer_the_parameters_of_a_sql_function_in_its_body(test_db: PgPool) {
    test_db
        .execute("create table param_users (id int primary key);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    for (content, typed) in [
        (
            "create function f(user_id int) returns setof param_users language sql \
             as $$ select * from param_users where id = u $$;",
            "id = u",
        ),
        (
            "create function f(user_id int) returns int language sql \
             begin atomic select f.u; end;",
            "f.u",
        ),
    ] {
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");

        let at = content.find(typed).expect("the typed text") + typed.len();
        let completions = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: TextSize::new(u32::try_from(at).unwrap()),
            })
            .expect("Unable to request completions");

        let first = completions.items.first().expect("a completion");
        assert_eq!(
            (first.label.as_str(), &first.kind, first.detail.as_deref()),
            (
                "user_id",
                &pgls_completions::CompletionItemKind::Parameter,
                Some("int4")
            ),
            "{content}"
        );

        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: path.clone(),
            })
            .expect("Unable to close test file");
    }
}

#[pgls_test_utils::db_test]
async fn completions_offer_the_variables_in_scope_in_a_plpgsql_body(test_db: PgPool) {
    test_db
        .execute("create table plpgsql_users (id int primary key, name text);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    // The parameters and variables offered at the `|` in the body, as `label: detail`, each
    // checked to replace what is typed before the cursor.
    let names = |body: &str| {
        let content = format!(
            "select 1;\ncreate function f(user_id int) returns int language plpgsql as $$\ndeclare\n  total int := 0;\n  user_name text;\nbegin\n{body}\n  return total;\nend $$;"
        );
        let at = content.find('|').expect("a cursor");
        let content = content.replace('|', "");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.clone(),
                version: 1,
            })
            .expect("Unable to open test file");
        let position = TextSize::new(u32::try_from(at).unwrap());
        let completions = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                project_key,
                path: path.clone(),
                position,
                generation: None,
            })
            .expect("Unable to request completions");
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: path.clone(),
            })
            .expect("Unable to close test file");
        let typed = content[..at]
            .rfind(|c: char| !c.is_alphanumeric() && c != '_')
            .map_or(0, |start| start + 1);
        completions
            .items
            .into_iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    pgls_completions::CompletionItemKind::Parameter
                        | pgls_completions::CompletionItemKind::Variable
                )
            })
            .map(|item| {
                let edit = item.completion_text.expect("a text edit");
                assert_eq!(
                    edit.range,
                    TextRange::new(TextSize::new(u32::try_from(typed).unwrap()), position),
                    "{body}"
                );
                format!("{}: {}", item.label, item.detail.unwrap_or_default())
            })
            .collect::<Vec<_>>()
    };

    // The condition of an `IF`.
    assert_eq!(
        names("  if tot| > 0 then\n    total := 1;\n  end if;"),
        ["total: int4"]
    );
    // The body of a loop, and its variable.
    assert_eq!(
        names("  for counter in 1..10 loop\n    total := total + coun|;\n  end loop;"),
        ["counter: int4"]
    );
    // An assignment.
    assert_eq!(
        names("  total := us|;"),
        ["user_id: int4", "user_name: text"]
    );
    // A SQL statement, whose `INTO` target PL/pgSQL blanks.
    assert_eq!(
        names("  select count(*) into total from plpgsql_users where id = user_i|;"),
        ["user_id: int4"]
    );
    // An exception handler sees `SQLSTATE` and `SQLERRM`.
    assert_eq!(
        names("  total := 1;\nexception when others then\n  raise notice '%', sqlerr|;"),
        ["sqlerrm: text"]
    );
    // A nested block's variable hides the parameter, and is out of scope after the block.
    assert_eq!(
        names("  declare user_id text; begin\n    user_name := user_i|;\n  end;"),
        ["user_id: text"]
    );
    assert_eq!(
        names("  declare inner_count int; begin null; end;\n  total := inner_c|;"),
        Vec::<String>::new()
    );
    // With nothing typed after the `:=` or `PERFORM` yet, which PL/pgSQL compiles.
    for body in ["  total := |;", "  perform |;"] {
        let offered = names(body);
        for name in ["total: int4", "user_id: int4", "user_name: text"] {
            assert!(
                offered.iter().any(|item| item == name),
                "{body}: {offered:?}"
            );
        }
    }
    // Between statements, nothing.
    assert_eq!(
        names("  total := 1;\n  |\n  total := 2;"),
        Vec::<String>::new()
    );

    // In a body that doesn't compile yet, the statement at the cursor is read from its text, and
    // the declared variables have their type as written.
    assert_eq!(
        names("  select count(*) into total from plpgsql_users where id = user_i|"),
        ["user_id: int4"]
    );
    assert_eq!(
        names("  total := us|"),
        ["user_id: int4", "user_name: text"]
    );
    assert_eq!(names("  if user_n| then"), ["user_name: text"]);
    // With nothing typed yet after an operator or an assignment. libpg_query compiles an
    // assignment without a value, so the next statement keeps this body from compiling.
    for body in [
        "  if total > | then",
        "  total := |\n  perform 1;",
        "  if | then",
        "  if |; then",
        "  return |;",
    ] {
        let offered = names(body);
        for name in ["total: int", "user_id: int4", "user_name: text"] {
            assert!(
                offered.iter().any(|item| item == name),
                "{body}: {offered:?}"
            );
        }
    }
    assert_eq!(
        names("  declare user_id text; begin\n    user_name := user_i|\n  end;"),
        ["user_id: text"]
    );
    assert_eq!(
        names("  select ';' /* ; end */ from plpgsql_users where name = user_n|"),
        ["user_name: text"]
    );
}

/// The statements of a `DO` block complete like those of a function: columns of the tables they
/// read, and the block's variables.
#[pgls_test_utils::db_test]
async fn completions_in_a_do_block(test_db: PgPool) {
    test_db
        .execute("create table do_block_users (id int primary key, user_name text);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    // The labels of the items of `kind` offered at the `|` in the body.
    let labels = |body: &str, kind: pgls_completions::CompletionItemKind| {
        let content =
            format!("select 1;\ndo $$\ndeclare\n  user_total int := 0;\nbegin\n{body}\nend $$;");
        let at = content.find('|').expect("a cursor");
        let content = content.replace('|', "");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content,
                version: 1,
            })
            .expect("Unable to open test file");
        let completions = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                project_key,
                path: path.clone(),
                position: TextSize::new(u32::try_from(at).unwrap()),
                generation: None,
            })
            .expect("Unable to request completions");
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: path.clone(),
            })
            .expect("Unable to close test file");
        completions
            .items
            .into_iter()
            .filter(|item| item.kind == kind)
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };

    let columns = labels(
        "  perform user_n| from do_block_users;",
        pgls_completions::CompletionItemKind::Column,
    );
    assert!(
        columns.iter().any(|label| label == "user_name"),
        "{columns:?}"
    );
    assert_eq!(
        labels(
            "  user_total := user_t|;",
            pgls_completions::CompletionItemKind::Variable
        ),
        ["user_total"]
    );
}

/// A workspace with the database `test_db`.
fn get_test_workspace_with_database(test_db: &PgPool) -> (WorkspaceServer, ProjectKey) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    get_test_workspace(Some(conf)).expect("Unable to create test workspace")
}

/// The labels of the completions of the kind named `kind`, like `Column`, at the `|` in
/// `content`, sorted.
fn completion_labels(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    content: &str,
    kind: &str,
) -> Vec<String> {
    let path = PgLSPath::new("test.sql");
    let at = content.find('|').expect("a cursor");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.replace('|', ""),
            version: 1,
        })
        .expect("Unable to open test file");
    let completions = workspace
        .get_completions(crate::features::completions::GetCompletionsParams {
            project_key,
            path: path.clone(),
            position: TextSize::new(u32::try_from(at).unwrap()),
            generation: None,
        })
        .expect("Unable to request completions");
    workspace
        .close_file(crate::workspace::CloseFileParams { project_key, path })
        .expect("Unable to close test file");
    let mut labels: Vec<_> = completions
        .items
        .into_iter()
        .filter(|item| item.kind.to_string() == kind)
        .map(|item| item.label)
        .collect();
    labels.sort();
    labels
}

/// After the name of a record whose row type is known, its fields: of a `%ROWTYPE`, a composite
/// type, a domain over one and a parameter of a row type, also after the label of its block.
#[pgls_test_utils::db_test]
async fn completions_of_the_fields_of_a_plpgsql_record(test_db: PgPool) {
    test_db
        .execute(
            "create table field_users (id int primary key, user_name text);
            create type field_pair as (a int, b text);
            create domain field_pair_domain as field_pair;",
        )
        .await
        .expect("setup sql failed");
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let fields = |content: String| completion_labels(&workspace, project_key, &content, "Column");

    for (expression, expected) in [
        ("r.|", ["id", "user_name"]),
        ("outer.r.|", ["id", "user_name"]),
        ("c.|", ["a", "b"]),
        ("d.|", ["a", "b"]),
        ("p.|", ["id", "user_name"]),
    ] {
        let content = format!(
            "select 1;
create function field_f(p field_users) returns void language plpgsql as $$
<<outer>>
declare
  r field_users%rowtype;
  c field_pair;
  d field_pair_domain;
begin
  perform {expression};
end $$;"
        );
        assert_eq!(fields(content), expected, "{expression}");
    }
    // Not of a scalar, nor of a record whose row type isn't known.
    for expression in ["n.|", "x.|"] {
        let content = format!(
            "create function field_g() returns void language plpgsql as $$
declare
  n int;
  x record;
begin
  perform {expression};
end $$;"
        );
        assert_eq!(fields(content), Vec::<String>::new(), "{expression}");
    }

    assert_eq!(
        fields("do $$\ndeclare\n  r field_users;\nbegin\n  perform r.|;\nend $$;".to_owned()),
        ["id", "user_name"]
    );
}

/// The names of `ALIAS FOR` declarations in scope, after the declaration.
#[pgls_test_utils::db_test]
async fn completions_of_plpgsql_aliases(test_db: PgPool) {
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let variables = |content: &str| completion_labels(&workspace, project_key, content, "Variable");

    assert_eq!(
        variables(
            "create function alias_f(int) returns void language plpgsql as $$
declare
  ali_first alias for $1;
  ali_total int;
  ali_sum alias for ali_total;
begin
  perform ali|;
end $$;"
        ),
        ["ali_first", "ali_sum", "ali_total"]
    );
    // Not before the declaration, nor outside of its block.
    assert_eq!(
        variables(
            "create function alias_g(int) returns void language plpgsql as $$
begin
  perform ali|;
  declare
    ali_first alias for $1;
  begin
  end;
end $$;"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        variables(
            "do $$\ndeclare\n  ali_total int;\n  ali_sum alias for ali_total;\nbegin\n  perform ali|;\nend $$;"
        ),
        ["ali_sum", "ali_total"]
    );
}

/// The type of a declaration of a `DECLARE` section, after its name, from the catalog, also
/// while the declaration is typed and the body doesn't compile.
#[pgls_test_utils::db_test]
async fn completions_of_types_in_plpgsql_declarations(test_db: PgPool) {
    test_db
        .execute("create type decl_mood as enum ('sad', 'happy');")
        .await
        .expect("setup sql failed");
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let types = |content: &str| completion_labels(&workspace, project_key, content, "Type");

    for declaration in [
        "m decl_m|;",
        "m decl_m|",
        "m constant decl_m| := 'sad';",
        "m |;",
    ] {
        let content = format!(
            "create function decl_f() returns void language plpgsql as $$
declare
  {declaration}
begin
end $$;"
        );
        assert!(
            types(&content).contains(&"decl_mood".to_owned()),
            "{declaration}: {:?}",
            types(&content)
        );
    }
    // Not on the name, nor in the default.
    for declaration in ["decl_m| int;", "m int := decl_m|;"] {
        let content = format!(
            "create function decl_f() returns void language plpgsql as $$
declare
  {declaration}
begin
end $$;"
        );
        assert_eq!(types(&content), Vec::<String>::new(), "{declaration}");
    }

    assert!(types("do $$\ndeclare\n  m decl_m|\nbegin\nend $$;").contains(&"decl_mood".to_owned()));
}

/// At the start of a statement of a PL/pgSQL body, the keywords that start PL/pgSQL's
/// statements besides those of SQL, also where nothing is typed yet and the body compiles.
#[pgls_test_utils::db_test]
async fn completions_of_plpgsql_statement_keywords(test_db: PgPool) {
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let keywords =
        |content: String| completion_labels(&workspace, project_key, &content, "Keyword");

    for (statements, expected) in [
        ("rai|", "raise"),
        ("perform 1;\n  ret|", "return"),
        ("if true then\n    per|\n  end if;", "perform"),
        ("|", "raise"),
        ("perform 1;\n  |\n  perform 2;", "raise"),
        ("sel|", "select"),
    ] {
        let content = format!(
            "create function kw_f() returns void language plpgsql as $$
begin
  {statements}
end $$;"
        );
        let found = keywords(content);
        assert!(
            found.iter().any(|label| label == expected),
            "{statements}: {found:?}"
        );
    }
    // Not in an expression.
    for statements in ["perform rai|;", "if rai| then null; end if;"] {
        let content = format!(
            "create function kw_f() returns void language plpgsql as $$
begin
  {statements}
end $$;"
        );
        let found = keywords(content);
        assert!(
            !found.iter().any(|label| label == "raise"),
            "{statements}: {found:?}"
        );
    }

    let found = keywords("do $$\nbegin\n  rai|\nend $$;".to_owned());
    assert!(found.iter().any(|label| label == "raise"), "{found:?}");
}

/// A completion in a PL/pgSQL body costs O(statement at the cursor + variables in scope) on top of
/// a completion in any statement: the names in scope are kept with the embedded statement, and
/// finding the body around the cursor scans its function. A file of 2,200 PL/pgSQL functions has
/// about 20,000 statements and expressions; in a release build, the first completion in its last
/// function takes 1.5 s, most of it parsing and walking the file before the statement, and the
/// next ones 63 ms.
///
/// In a body that doesn't compile, a completion also scans the body and parses the statement at
/// the cursor with tree-sitter, O(body), each time: nothing is cached.
///
/// Outside of the SQL, at the start of a statement or at the type of a declaration, a completion
/// looks the word at the cursor up in the body's split, O(log tokens + log pieces + depth +
/// declarations), parses the word with tree-sitter, and offers the keywords of PL/pgSQL besides
/// those of SQL, or the types of the snapshot, O(types). In a debug build, they take 51 ms and
/// 3 ms after the first completion, and the next completion in an expression 157 ms.
#[pgls_test_utils::db_test]
async fn completions_in_a_plpgsql_body_of_a_large_file(test_db: PgPool) {
    test_db
        .execute("create table plpgsql_timing (id int);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    let functions = 2_200;
    let content = (0..functions)
        .map(|i| {
            format!(
                "create function f{i}(a int) returns int language plpgsql as $$
declare
  b int := a + {i};
begin
  insert into plpgsql_timing values (a);
  if b > 0 then
    b := b + 1;
  end if;
  for i in 1..b loop b := b - i; end loop;
  return b;
end $$;\n"
            )
        })
        .collect::<String>();
    let condition = content.rfind("b > 0").unwrap();
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");

    // The time a completion at `position` takes, which offers `label` of `kind`.
    let complete_with =
        |position: usize, label: &str, kind: pgls_completions::CompletionItemKind| {
            let start = Instant::now();
            let completions = workspace
                .get_completions(crate::features::completions::GetCompletionsParams {
                    project_key,
                    path: path.clone(),
                    position: TextSize::new(u32::try_from(position).unwrap()),
                    generation: None,
                })
                .expect("Unable to request completions");
            let elapsed = start.elapsed();
            assert!(
                completions
                    .items
                    .iter()
                    .any(|item| item.label == label && item.kind == kind),
                "{:?}",
                completions.items
            );
            elapsed
        };
    let complete = |position: usize| {
        complete_with(
            position,
            "b",
            pgls_completions::CompletionItemKind::Variable,
        )
    };
    let first = complete(condition + 1);
    let next = complete(condition + 1);
    eprintln!("first completion: {first:?}, next: {next:?}");
    assert!(first < Duration::from_secs(60), "{first:?}");
    assert!(next < Duration::from_secs(5), "{next:?}");

    // At the start of a statement and at the type of a declaration, outside of the SQL.
    let statement_start = content.rfind("\n  if b").unwrap() + "\n ".len();
    let declaration_type = content.rfind("b int").unwrap() + "b in".len();
    for (position, label, kind) in [
        (
            statement_start,
            "raise",
            pgls_completions::CompletionItemKind::Keyword,
        ),
        (
            declaration_type,
            "int4",
            pgls_completions::CompletionItemKind::Type,
        ),
    ] {
        let elapsed = complete_with(position, label, kind);
        eprintln!("{label}: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(5), "{label}: {elapsed:?}");
    }

    // The last function's condition is being typed, so its body doesn't compile.
    let typed = "b > ".len();
    let mut content = content;
    content.replace_range(condition + typed..condition + typed + 1, "");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            version: 2,
            content,
        })
        .expect("Unable to change test file");
    let first = complete(condition + typed);
    let next = complete(condition + typed);
    eprintln!("in a body that doesn't compile, first: {first:?}, next: {next:?}");
    assert!(first < Duration::from_secs(60), "{first:?}");
    assert!(next < Duration::from_secs(5), "{next:?}");
}

#[pgls_test_utils::db_test]
async fn completions_see_the_ddl_before_the_statement(test_db: PgPool) {
    test_db
        .execute("create schema auth; create table auth.users (id serial primary key);")
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");

    let labels = |content: &str| {
        let position = content
            .find('|')
            .map(|idx| pgls_text_size::TextSize::new(idx as u32))
            .expect("Unable to find cursor position in test content");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.replace('|', ""),
                version: 1,
            })
            .expect("Unable to open test file");
        let completions = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position,
            })
            .expect("Unable to request completions");
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: path.clone(),
            })
            .expect("Unable to close test file");
        completions
            .items
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };

    let tables = labels(
        "create table auth.sessions (id int, token text);\n\
         drop table auth.users;\n\
         select * from auth.|;\n\
         create table auth.later (id int);",
    );
    assert!(tables.contains(&"sessions".to_string()), "{tables:?}");
    assert!(!tables.contains(&"users".to_string()), "{tables:?}");
    assert!(!tables.contains(&"later".to_string()), "{tables:?}");

    let columns = labels(
        "create table auth.sessions (id int, token text);\n\
         select tok| from auth.sessions;",
    );
    assert!(columns.contains(&"token".to_string()), "{columns:?}");

    // The columns of a CTE over a table that the file creates.
    let cte_columns = labels(
        "create table auth.sessions (id int, token text);\n\
         with s as (select token as session_token from auth.sessions) select s.| from s;",
    );
    assert_eq!(cte_columns, ["session_token"]);
}

/// Whether the diagnostic comes from a rule of the `typecheck` group.
fn is_typecheck(diagnostic: &pgls_diagnostics::serde::Diagnostic) -> bool {
    diagnostic.category().is_some_and(|category| {
        category.name().strip_prefix("lint/").is_some_and(|rule| {
            pgls_analyser::METADATA.group_of(rule) == Some(pgls_analyser::TYPECHECK_GROUP)
        })
    })
}

fn get_statement_execution_workspace(
    test_db: &PgPool,
    allow_statement_executions_against: &[String],
) -> (WorkspaceServer, ProjectKey) {
    get_statement_execution_workspace_with_timeout(
        test_db,
        allow_statement_executions_against,
        None,
    )
}

fn get_statement_execution_workspace_with_timeout(
    test_db: &PgPool,
    allow_statement_executions_against: &[String],
    statement_timeout_secs: Option<u16>,
) -> (WorkspaceServer, ProjectKey) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some(test_db.connect_options().get_host().to_string()),
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            allow_statement_executions_against: Some(StringSet::from_iter(
                allow_statement_executions_against.iter().cloned(),
            )),
            statement_timeout_secs,
            ..Default::default()
        }),
        ..Default::default()
    });

    get_test_workspace(Some(conf)).expect("Unable to create test workspace")
}

/// Executes the single statement in `sql` through its code action, returning the action's
/// disabled reason and the result.
fn execute_sql(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    sql: &str,
) -> (Option<String>, ExecuteStatementResult) {
    execute_sql_at(workspace, project_key, sql, TextSize::new(0))
}

/// Like [execute_sql], for the statement at `cursor_position`.
fn execute_sql_at(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    sql: &str,
    cursor_position: TextSize,
) -> (Option<String>, ExecuteStatementResult) {
    let path = PgLSPath::new("execute.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: sql.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let action = workspace
        .pull_code_actions(CodeActionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            cursor_position,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull code actions")
        .actions
        .into_iter()
        .find_map(|action| match action.kind {
            CodeActionKind::Command(CommandAction {
                category: CommandActionCategory::ExecuteStatement(statement_id),
            }) => Some((action.disabled_reason, statement_id)),
            _ => None,
        });
    let (disabled_reason, statement_id) =
        action.expect("Did not find the execute statement action");

    let result = workspace
        .execute_statement(ExecuteStatementParams {
            project_key,
            path: path.clone(),
            statement_id,
        })
        .expect("Unable to execute statement");

    workspace
        .close_file(crate::workspace::CloseFileParams { project_key, path })
        .expect("Unable to close test file");

    (disabled_reason, result)
}

fn allow_test_host(test_db: &PgPool) -> Vec<String> {
    vec![format!("{}/*", test_db.connect_options().get_host())]
}

#[pgls_test_utils::db_test]
async fn execute_statement_is_disabled_without_matching_pattern(test_db: PgPool) {
    let (workspace, project_key) = get_statement_execution_workspace(&test_db, &[]);

    let (disabled_reason, result) = execute_sql(
        &workspace,
        project_key,
        "create table not_created (id int);",
    );

    let host = test_db.connect_options().get_host().to_string();
    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let reason = format!(
        "Statement execution is disabled for `{host}:5432/{database}`. Add a matching pattern to `db.allowStatementExecutionsAgainst`, e.g. [\"{host}:5432/*\"]."
    );
    assert_eq!(disabled_reason.as_deref(), Some(reason.as_str()));
    assert_eq!(
        result,
        ExecuteStatementResult {
            message: reason,
            ..Default::default()
        }
    );

    let table_exists: bool = sqlx::query_scalar(
        "select exists (select 1 from pg_catalog.pg_tables where tablename = 'not_created')",
    )
    .fetch_one(&test_db)
    .await
    .unwrap();
    assert!(!table_exists, "A disabled statement must not be executed");
}

#[pgls_test_utils::db_test]
async fn execute_statement_refuses_goose_envsub_expansions(test_db: PgPool) {
    test_db
        .execute("create table audit_log (message text);")
        .await
        .unwrap();
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: PartialConfiguration {
                migrations: Some(PartialMigrationsConfiguration {
                    tool: Some(MigrationTool::Goose),
                    ..Default::default()
                }),
                ..Default::default()
            },
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .expect("Unable to update the settings");

    // goose inserts the value of `MESSAGE`, which we don't know.
    let sql = "-- +goose Up\n-- +goose ENVSUB ON\ninsert into audit_log (message) values ('${MESSAGE}');\n";
    let (disabled_reason, result) = execute_sql_at(
        &workspace,
        project_key,
        sql,
        TextSize::try_from(sql.find("insert").unwrap()).unwrap(),
    );

    assert_eq!(
        disabled_reason.as_deref(),
        Some(PLACEHOLDER_EXECUTION_DISABLED)
    );
    assert_eq!(
        result,
        ExecuteStatementResult {
            message: PLACEHOLDER_EXECUTION_DISABLED.into(),
            ..Default::default()
        }
    );
    let rows: i64 = sqlx::query_scalar("select count(*) from audit_log")
        .fetch_one(&test_db)
        .await
        .unwrap();
    assert_eq!(
        rows, 0,
        "A statement with an expansion must not be executed"
    );
}

#[pgls_test_utils::db_test]
async fn execute_statement_ignores_invalid_patterns(test_db: PgPool) {
    let mut patterns = vec!["local[host/*".to_string()];
    patterns.extend(allow_test_host(&test_db));
    let (workspace, project_key) = get_statement_execution_workspace(&test_db, &patterns);

    let (disabled_reason, result) = execute_sql(&workspace, project_key, "select 1 as one;");

    assert_eq!(disabled_reason, None);
    assert_eq!(result.rows, [[Some("1".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_rows(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select 1 as id, null::text as name, array[1, 2] as numbers, interval '1 day' as span, '{\"a\": 1}'::jsonb as data
         union all
         select 2, 'two', null, null, null;",
    );

    assert_eq!(
        result,
        ExecuteStatementResult {
            message: "2 rows".into(),
            columns: ["id", "name", "numbers", "span", "data"]
                .map(String::from)
                .into(),
            rows: vec![
                vec![
                    Some("1".into()),
                    None,
                    Some("{1,2}".into()),
                    Some("1 day".into()),
                    Some("{\"a\": 1}".into()),
                ],
                vec![Some("2".into()), Some("two".into()), None, None, None],
            ],
            truncated: false,
            ..Default::default()
        }
    );
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_columns_without_rows(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(&workspace, project_key, "select 1 as id where false;");

    assert_eq!(
        result,
        ExecuteStatementResult {
            message: "0 rows".into(),
            columns: vec!["id".into()],
            ..Default::default()
        }
    );
}

#[pgls_test_utils::db_test]
async fn execute_statement_truncates_rows(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select generate_series(1, 150) as n;",
    );

    assert!(result.truncated);
    assert_eq!(result.rows.len(), EXECUTE_STATEMENT_MAX_ROWS);
    assert_eq!(result.rows.last(), Some(&vec![Some("100".to_string())]));
    assert_eq!(result.rows_affected, None);
    assert_eq!(result.message, "Showing the first 100 rows (truncated).");

    // The connection is still usable after the dropped rows.
    let (_, result) = execute_sql(&workspace, project_key, "select 'next' as value;");
    assert_eq!(result.rows, [[Some("next".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_reports_rows_affected(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(&workspace, project_key, "create table executed (id int);");
    assert_eq!(
        result,
        ExecuteStatementResult {
            message: "Successfully executed statement. Rows affected: 0".into(),
            rows_affected: Some(0),
            ..Default::default()
        }
    );

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "insert into executed values (1), (2);",
    );
    assert_eq!(
        result,
        ExecuteStatementResult {
            message: "Successfully executed statement. Rows affected: 2".into(),
            rows_affected: Some(2),
            ..Default::default()
        }
    );

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "delete from executed where id = 1 returning id;",
    );
    assert_eq!(result.columns, ["id"]);
    assert_eq!(result.rows, [[Some("1".to_string())]]);
    assert_eq!(result.rows_affected, None);
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_sql_errors_without_disabling_the_database(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(&workspace, project_key, "select 1 / 0;");
    assert_eq!(
        result,
        ExecuteStatementResult {
            message: "Statement failed: division by zero".into(),
            error: Some(ExecuteStatementError {
                message: "division by zero".into(),
                code: "22012".into(),
                detail: None,
                hint: None,
                position: None,
            }),
            ..Default::default()
        }
    );

    // A failed statement says nothing about the connection, so the database stays available.
    let (_, result) = execute_sql(&workspace, project_key, "select 1 as one;");
    assert_eq!(result.rows, [[Some("1".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_detail_and_hint(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "do $$ begin raise exception 'failed' using detail = 'the detail', hint = 'the hint'; end $$;",
    );

    let error = result.error.expect("expected an error");
    assert_eq!(error.code, "P0001");
    assert_eq!(error.detail.as_deref(), Some("the detail"));
    assert_eq!(error.hint.as_deref(), Some("the hint"));
}

#[pgls_test_utils::db_test]
async fn execute_statement_rolls_back_the_transaction_it_opens(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(&workspace, project_key, "begin;");
    assert_eq!(
        result.message,
        "Successfully executed statement. Rows affected: 0. The open transaction was rolled back, as executed statements don't share a session."
    );

    // In autocommit mode, `now()` is the start of this very statement.
    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select now() = statement_timestamp() as autocommit;",
    );
    assert_eq!(result.rows, [[Some("t".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_resets_session_settings(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(&workspace, project_key, "set search_path to pg_catalog;");
    assert_eq!(result.error, None);
    let (_, result) = execute_sql(&workspace, project_key, "show search_path;");
    assert_eq!(result.rows, [[Some("\"$user\", public".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn executed_statements_do_not_affect_the_server_connections(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let db = workspace
        .settings()
        .get_settings(project_key)
        .unwrap()
        .db
        .clone();
    let pools = workspace.database.pools(&db).unwrap().unwrap();
    let pool = pools.pool;

    execute_sql(&workspace, project_key, "begin;");
    execute_sql(&workspace, project_key, "set search_path to pg_catalog;");

    // The session reset after a statement drops the prepared statements that sqlx caches on the
    // connection, so the language server's own queries must not share it. Opening the file and
    // pulling its code actions use the language server's own pool, so only check that the
    // statements ran on the other one.
    assert!(
        pools.statement_pool.size() > 0,
        "the statements didn't run on the pool for executed statements"
    );
    // The language server's own queries see neither the transaction nor the setting.
    workspace
        .catalog(&db, workspace.now())
        .unwrap()
        .expect("snapshot");
    // `now()` is the start of the statement in autocommit mode. Over the extended query
    // protocol, `statement_timestamp()` moves on with every message, so use the simple one.
    let row = sqlx::raw_sql("select now() = statement_timestamp(), current_setting('search_path')")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        row.get::<bool, _>(0),
        "the connection is inside a transaction"
    );
    assert_eq!(row.get::<String, _>(1), "\"$user\", public");
}

/// A PgBouncer with default settings refuses the login of an executed statement. That says so, and
/// doesn't hold back the language server's own queries.
#[pgls_test_utils::db_test]
async fn execute_statement_refused_by_pgbouncer_leaves_hover_working(test_db: PgPool) {
    use crate::workspace::{InvalidateSnapshotParams, SnapshotScope};

    test_db
        .execute("create table bounced (some_column int);")
        .await
        .unwrap();
    let options = test_db.connect_options();
    let port = pgls_test_utils::pgbouncer::spawn(options.get_host(), options.get_port()).unwrap();
    let (workspace, project_key) = get_test_workspace(Some(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            port: Some(port),
            database: options.get_database().map(str::to_string),
            allow_statement_executions_against: Some(StringSet::from_iter([
                "127.0.0.1/*".to_string()
            ])),
            ..Default::default()
        }),
        ..Default::default()
    }))
    .unwrap();

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "create table not_created (id int);",
    );
    assert_eq!(
        result.message,
        "Executing a statement needs a direct connection to Postgres, but `db` connects through a connection pooler such as PgBouncer."
    );
    assert_eq!(result.error.unwrap().code, "08P01");

    // Load the schema again, so that hover needs the connection.
    workspace
        .invalidate_snapshot(InvalidateSnapshotParams {
            scope: SnapshotScope::All,
        })
        .unwrap();
    let path = PgLSPath::new("hover.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "select some_column from bounced;".into(),
            version: 1,
        })
        .unwrap();
    let hover = workspace
        .on_hover(OnHoverParams {
            generation: None,
            project_key,
            path,
            position: TextSize::new(26),
        })
        .unwrap();
    let hover = format!("{hover:?}");
    assert!(hover.contains("some_column"), "{hover}");
}

#[pgls_test_utils::db_test]
async fn execute_statement_times_out(test_db: PgPool) {
    let (workspace, project_key) = get_statement_execution_workspace_with_timeout(
        &test_db,
        &allow_test_host(&test_db),
        Some(1),
    );

    let (_, result) = execute_sql(&workspace, project_key, "select pg_sleep(10);");

    // Postgres canceled it. Without the timeout, it returns a row after 10 seconds.
    assert_eq!(
        result.error.map(|error| error.code).as_deref(),
        Some("57014")
    );
}

/// Opens a file with the single statement in `sql`, and returns how to execute it.
fn open_statement(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    sql: &str,
) -> ExecuteStatementParams {
    let path = PgLSPath::new("execute.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: sql.into(),
            version: 1,
        })
        .unwrap();
    let statement_id = workspace
        .pull_code_actions(CodeActionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            cursor_position: TextSize::new(0),
            only: vec![],
            skip: vec![],
        })
        .unwrap()
        .actions
        .into_iter()
        .find_map(|action| match action.kind {
            CodeActionKind::Command(CommandAction {
                category: CommandActionCategory::ExecuteStatement(statement_id),
            }) => Some(statement_id),
            _ => None,
        })
        .unwrap();
    ExecuteStatementParams {
        project_key,
        path,
        statement_id,
    }
}

#[pgls_test_utils::db_test]
async fn execute_statement_can_be_cancelled(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let params = open_statement(&workspace, project_key, "select pg_sleep(30);");

    let start = Instant::now();
    let result = std::thread::scope(|scope| {
        let execution = scope.spawn(|| workspace.execute_statement(params.clone()));
        // Cancel as soon as the execution is registered, likely before the statement reached
        // the backend, which ignores a cancel until then.
        let registered = Instant::now();
        while workspace.running_statements.is_empty() {
            assert!(registered.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        workspace
            .cancel_statement_execution(params.clone())
            .unwrap();
        execution.join().unwrap().unwrap()
    });

    assert_eq!(
        result.error.map(|error| error.code).as_deref(),
        Some("57014")
    );
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    assert!(workspace.running_statements.is_empty());
}

/// A login that the server rejects drops the pools, but a statement that still runs on them can be
/// cancelled: its cancel needs a connection of them.
#[pgls_test_utils::db_test]
async fn a_running_statement_can_be_cancelled_after_a_rejected_login(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let params = open_statement(&workspace, project_key, "select pg_sleep(30);");
    let db = workspace
        .settings()
        .get_settings(project_key)
        .unwrap()
        .db
        .clone();

    let start = Instant::now();
    let workspace = Arc::new(workspace);
    let execution = std::thread::spawn({
        let (workspace, params) = (Arc::clone(&workspace), params.clone());
        move || workspace.execute_statement(params)
    });
    let running = "select exists (select from pg_stat_activity where datname = current_database() \
         and state = 'active' and query like '%pg_sleep(30)%' and pid <> pg_backend_pid())";
    while !sqlx::query_scalar::<_, bool>(running)
        .fetch_one(&test_db)
        .await
        .unwrap()
    {
        assert!(start.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let rejected = crate::diagnostics::DatabaseConnectionError {
        message: "password authentication failed".to_string(),
        code: Some("28P01".to_string()),
        connection_failure: true,
        refused: false,
    };
    workspace.record_result::<()>(
        &mut workspace.state.lock(),
        workspace.now(),
        ConnectionKey::from(&db),
        &Err(WorkspaceError::DatabaseConnectionError(rejected)),
    );
    assert_eq!(workspace.database.pool_count(), 0);
    workspace.cancel_statement_execution(params).unwrap();
    let result = execution.join().unwrap().unwrap();
    assert_eq!(
        result.error.map(|error| error.code).as_deref(),
        Some("57014")
    );
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// A statement can raise the code of a rejected login itself, which says nothing about the
/// connection.
#[pgls_test_utils::db_test]
async fn a_statement_that_raises_a_rejected_login_keeps_the_connection(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let raise = "do $$ begin raise exception 'wrong password' using errcode = '28P01'; end $$;";
    let (_, result) = execute_sql(&workspace, project_key, raise);
    assert_eq!(
        result.error.map(|error| error.code).as_deref(),
        Some("28P01")
    );
    let (_, result) = execute_sql(&workspace, project_key, "select 1 as one;");
    assert_eq!(result.rows, [[Some("1".to_string())]]);
}

/// The settings of a server that rejects every login, without a password.
fn rejecting_database(port: u16) -> PartialDatabaseConfiguration {
    PartialDatabaseConfiguration {
        host: Some("127.0.0.1".to_string()),
        port: Some(port),
        allow_statement_executions_against: Some(StringSet::from_iter(["127.0.0.1/*".to_string()])),
        ..Default::default()
    }
}

/// After a rejected login, nothing logs in until the wait ends: executing a statement says why
/// instead, and how to try again. Invalidating the snapshot does, at once.
#[test]
fn nothing_logs_in_after_a_rejected_login_until_the_user_retries() {
    use super::backoff::REJECTED_LOGIN_RETRY;
    use crate::features::diagnostics::CheckDatabaseConnectionParams;
    use crate::workspace::{InvalidateSnapshotParams, SnapshotScope};

    let server = pgls_test_utils::rejecting_server::RejectingServer::start(
        "28P01",
        "password authentication failed for user \"postgres\"",
    )
    .unwrap();
    let clock = Clock::default();
    let workspace = WorkspaceServer::with_clock(BackoffDurations::default(), clock.clone());
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: None,
            real_path: None,
        })
        .unwrap();
    let mut configuration = PartialConfiguration::init();
    configuration.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            password: Some("hunter2".to_string()),
            ..rejecting_database(server.port)
        }),
        ..Default::default()
    });
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration,
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .unwrap();
    let check = || {
        workspace
            .check_database_connection(CheckDatabaseConnectionParams {
                project_key,
                path: None,
                paths: None,
            })
            .unwrap()
    };
    let message = format!(
        "The login to postgres@127.0.0.1:{}/postgres was rejected: password authentication failed for user \"postgres\". Correct the password or the connection settings, then run the command \"Invalidate Snapshot\" (`pgls.invalidateSnapshot`) to try again.",
        server.port
    );

    assert_eq!(check().rejected_logins, std::slice::from_ref(&message));
    let logins = server.passwords().len();
    assert!(logins > 0);

    clock.advance(REJECTED_LOGIN_RETRY - Duration::from_millis(1));
    let (disabled, result) = execute_sql(&workspace, project_key, "select 1;");
    assert_eq!((disabled, &result.message), (None, &message));
    let checked = check();
    assert_eq!(checked.rejected_logins, [message]);
    assert_eq!(checked.retry_after_ms, Some(1));
    assert_eq!(server.passwords().len(), logins);

    // The command is offered during the wait.
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "select 1;".into(),
            version: 1,
        })
        .unwrap();
    let actions = workspace
        .pull_code_actions(CodeActionsParams {
            generation: None,
            project_key,
            path,
            cursor_position: TextSize::new(0),
            only: vec![],
            skip: vec![],
        })
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        action.kind,
        CodeActionKind::Command(CommandAction {
            category: CommandActionCategory::InvalidateSnapshot,
        })
    ) && action.disabled_reason.is_none()));
    assert_eq!(server.passwords().len(), logins);

    workspace
        .invalidate_snapshot(InvalidateSnapshotParams {
            scope: SnapshotScope::All,
        })
        .unwrap();
    check();
    let retried = server.passwords().len();
    assert!(retried > logins);

    clock.advance(REJECTED_LOGIN_RETRY);
    check();
    assert!(server.passwords().len() > retried);
}

/// The pools keep the password they were created with, so an explicit retry after a rejected
/// login reads the password file again.
#[test]
fn a_retry_uses_the_corrected_password_file() {
    use crate::features::diagnostics::CheckDatabaseConnectionParams;
    use crate::workspace::{InvalidateSnapshotParams, SnapshotScope};

    // The password file is an environment variable of the process, so the test runs in its own.
    const CHILD: &str = "PGLS_TEST_PASSWORD_FILE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let passfile = tempfile::NamedTempFile::new().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workspace::server::tests::a_retry_uses_the_corrected_password_file",
            ])
            .env(CHILD, "1")
            .env("PGPASSFILE", passfile.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let passfile = std::env::var_os("PGPASSFILE").unwrap();
    let write = |password| std::fs::write(&passfile, format!("*:*:*:*:{password}\n")).unwrap();
    let server = pgls_test_utils::rejecting_server::RejectingServer::start(
        "28P01",
        "password authentication failed",
    )
    .unwrap();
    let (workspace, project_key) = get_test_workspace(Some(PartialConfiguration {
        db: Some(rejecting_database(server.port)),
        ..Default::default()
    }))
    .unwrap();
    let check = || {
        workspace
            .check_database_connection(CheckDatabaseConnectionParams {
                project_key,
                path: None,
                paths: None,
            })
            .unwrap()
    };

    write("wrong");
    check();
    write("corrected");
    check();
    let passwords = server.passwords();
    assert!(!passwords.is_empty() && passwords.iter().all(|password| password == "wrong"));

    workspace
        .invalidate_snapshot(InvalidateSnapshotParams {
            scope: SnapshotScope::All,
        })
        .unwrap();
    check();
    let retried = server.passwords().split_off(passwords.len());
    assert!(!retried.is_empty() && retried.iter().all(|password| password == "corrected"));
}

/// The connection of two statements dies without a word while they run: one has a timeout, the
/// other is cancelled. Both end shortly after, say that their outcome is unknown, and give their
/// place in the pool back. The one with the timeout did commit, so the schema is loaded again.
#[pgls_test_utils::db_test]
async fn execute_statement_ends_when_its_connection_dies(test_db: PgPool) {
    const COMMITS: &str =
        "do $$ begin perform pg_sleep(1.5); create table made_unheard (id int); end $$;";
    let proxy = Proxy::new(&test_db, Slow::Nothing, Duration::from_secs(10));
    let workspace_of = |statement_timeout_secs| {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                connection_string: proxy.settings.connection_string.clone(),
                allow_statement_executions_against: Some(StringSet::from_iter([
                    "127.0.0.1/*".to_string()
                ])),
                statement_timeout_secs: Some(statement_timeout_secs),
                ..Default::default()
            }),
            ..Default::default()
        });
        let (workspace, project_key) =
            get_test_workspace(Some(conf)).expect("Unable to create test workspace");
        (Arc::new(workspace), project_key)
    };
    let (timed, cancelled) = (workspace_of(2), workspace_of(0));
    let running = async || {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from pg_stat_activity where datname = current_database() \
             and state = 'active' and pid <> pg_backend_pid() and query like '%pg_sleep%'",
        )
        .fetch_one(&test_db)
        .await
        .unwrap()
    };

    let execute = |(workspace, project_key): &(Arc<WorkspaceServer>, ProjectKey), sql| {
        let (workspace, project_key) = (Arc::clone(workspace), *project_key);
        std::thread::spawn(move || execute_sql(&workspace, project_key, sql).1)
    };
    let committed = execute(&timed, COMMITS);
    let ended = execute(&cancelled, "select pg_sleep(60);");
    let started = Instant::now();
    while running().await < 2 {
        assert!(started.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    proxy.silence();
    let silenced = Instant::now();
    for params in cancelled.0.running_statements.params() {
        cancelled.0.cancel_statement_execution(params).unwrap();
    }
    let (committed, ended) = (committed.join().unwrap(), ended.join().unwrap());
    let waited = silenced.elapsed();
    assert!(waited < Duration::from_secs(30), "{waited:?}");

    for result in [committed, ended] {
        assert_eq!(
            result.error.map(|error| error.code).as_deref(),
            Some("08007")
        );
    }
    for (workspace, project_key) in [&timed, &cancelled] {
        for pools in workspace.database.cached_pools() {
            assert_eq!(pools.statement_pool.size(), 0);
        }
        let (_, next) = execute_sql(workspace, *project_key, "select 1;");
        assert_eq!(next.message, "1 row");
    }
    let settings = timed.0.settings().get_settings(timed.1).unwrap().db.clone();
    let catalog = timed.0.catalog(&settings, timed.0.now()).unwrap().unwrap();
    assert!(
        catalog
            .tables
            .iter()
            .any(|table| table.name == "made_unheard")
    );
}

#[pgls_test_utils::db_test]
async fn execute_statement_stops_a_truncated_query_early(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    // The first execution connects and loads the schema for the code actions, which isn't timed.
    execute_sql(&workspace, project_key, "select 1 as one;");

    // Without the cursor, Postgres would produce and send all 50 million rows.
    let start = Instant::now();
    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select generate_series(1, 50000000) as n",
    );
    let (_, next) = execute_sql(&workspace, project_key, "select 1 as one;");

    assert!(result.truncated);
    assert_eq!(result.rows.len(), EXECUTE_STATEMENT_MAX_ROWS);
    assert_eq!(next.rows, [[Some("1".to_string())]]);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[pgls_test_utils::db_test]
async fn execute_statement_completes_a_truncated_command(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    execute_sql(&workspace, project_key, "create table inserted (id int);");
    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "insert into inserted select generate_series(1, 1000) returning id;",
    );
    assert!(result.truncated);
    assert_eq!(result.rows.len(), EXECUTE_STATEMENT_MAX_ROWS);

    let (_, result) = execute_sql(&workspace, project_key, "select count(*) from inserted;");
    assert_eq!(result.rows, [[Some("1000".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_cuts_long_values(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    // The cut falls into the middle of an `ä`.
    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select repeat('x', 20000000) as big, 'x' || repeat('ä', 10000) as umlauts, 'short' as short;",
    );

    assert!(result.truncated_values);
    let [big, umlauts, short] = result.rows[0].clone().try_into().unwrap();
    let big = big.unwrap();
    assert_eq!(big.len(), EXECUTE_STATEMENT_MAX_VALUE_SIZE + '…'.len_utf8());
    assert!(big.ends_with('…'));
    let umlauts = umlauts.unwrap();
    assert_eq!(
        umlauts.len(),
        EXECUTE_STATEMENT_MAX_VALUE_SIZE - 1 + '…'.len_utf8()
    );
    assert!(umlauts.ends_with("ää…"));
    assert_eq!(short.as_deref(), Some("short"));
}

#[pgls_test_utils::db_test]
async fn execute_statement_caps_the_result_size(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "select repeat('x', 10000) as a, repeat('y', 10000) as b from generate_series(1, 150);",
    );

    assert!(result.truncated);
    assert!(!result.truncated_values);
    assert_eq!(
        result.rows.len(),
        EXECUTE_STATEMENT_MAX_RESULT_SIZE / (2 * EXECUTE_STATEMENT_MAX_VALUE_SIZE)
    );
    assert_eq!(result.message, "Showing the first 50 rows (truncated).");
}

#[pgls_test_utils::db_test]
async fn execute_statement_refuses_copy_with_the_client(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    execute_sql(
        &workspace,
        project_key,
        "create table copy_target (id int);",
    );

    let (_, result) = execute_sql(&workspace, project_key, "copy (select 1) to stdout;");
    assert_eq!(
        result.message,
        "`COPY ... TO STDOUT` can't be executed from the editor. Use `\\copy` in psql, or a file on the database server."
    );
    let (_, result) = execute_sql(&workspace, project_key, "copy copy_target from stdin;");
    assert!(
        result
            .message
            .starts_with("`COPY ... FROM STDIN` can't be executed")
    );

    let (_, result) = execute_sql(&workspace, project_key, "select 1 as one;");
    assert_eq!(result.rows, [[Some("1".to_string())]]);
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_notices(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));

    let (_, result) = execute_sql(
        &workspace,
        project_key,
        "do $$ begin raise notice 'hello'; raise warning 'careful'; end $$;",
    );

    assert_eq!(result.notices, ["NOTICE: hello", "WARNING: careful"]);
    assert_eq!(
        result.message,
        "Successfully executed statement. Rows affected: 0\nNOTICE: hello\nWARNING: careful"
    );
}

#[pgls_test_utils::db_test]
async fn executed_ddl_refreshes_the_snapshot(test_db: PgPool) {
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let other = PgLSPath::new("other.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: other.clone(),
            content: "select id from created_by_execute;".into(),
            version: 1,
        })
        .unwrap();
    let typecheck_findings = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: other.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .iter()
            .filter(|diagnostic| is_typecheck(diagnostic))
            .count()
    };
    assert!(typecheck_findings() > 0, "the table should be unknown");

    execute_sql(
        &workspace,
        project_key,
        "create table created_by_execute (id int);",
    );

    assert_eq!(typecheck_findings(), 0);
}

#[pgls_test_utils::db_test]
async fn only_executed_statements_that_may_change_the_schema_drop_the_snapshot(test_db: PgPool) {
    sqlx::raw_sql(
        "create table refreshed (id int); create materialized view refreshed_view as select id from refreshed;
        create table duplicated (id int); insert into duplicated values (1), (1);
        create procedure commit_and_fail() language plpgsql as $$
            begin create table created_by_call (id int); commit; raise exception 'failed'; end
        $$;",
    )
    .execute(&test_db)
    .await
    .unwrap();
    let (workspace, project_key) =
        get_statement_execution_workspace(&test_db, &allow_test_host(&test_db));
    let db = workspace
        .settings()
        .get_settings(project_key)
        .unwrap()
        .db
        .clone();
    let snapshot = || {
        workspace
            .catalog(&db, workspace.now())
            .unwrap()
            .expect("snapshot")
    };
    let execute = |sql: &str| {
        let (_, result) = execute_sql(&workspace, project_key, sql);
        assert_eq!(result.error, None, "{sql}");
    };

    let before = snapshot();
    for sql in [
        "set search_path to pg_catalog;",
        "explain select 1;",
        "explain analyze select 1;",
        "truncate refreshed;",
        "refresh materialized view refreshed_view;",
    ] {
        execute(sql);
        assert!(Arc::ptr_eq(&before, &snapshot()), "{sql}");
    }

    // Hover shows the row estimates that `analyze` refreshes.
    execute("analyze refreshed;");
    let analyzed = snapshot();
    assert!(!Arc::ptr_eq(&before, &analyzed));

    execute("explain analyze create table created_by_explain as select 1 as id;");
    let after = snapshot();
    assert!(!Arc::ptr_eq(&analyzed, &after));
    assert!(analyzed.find_tables("created_by_explain", None).is_empty());
    assert_eq!(after.find_tables("created_by_explain", None).len(), 1);

    let fail = |sql: &str| {
        let (_, result) = execute_sql(&workspace, project_key, sql);
        assert!(result.error.is_some(), "{sql}");
    };

    for sql in [
        "create table not_created (id intt);",
        "create unique index not_created on duplicated (id);",
    ] {
        fail(sql);
        assert!(Arc::ptr_eq(&after, &snapshot()), "{sql}");
    }

    // These commit the table before they fail.
    fail("call commit_and_fail();");
    assert_eq!(snapshot().find_tables("created_by_call", None).len(), 1);
    fail(
        "do $$ begin create table created_by_do (id int); commit; raise exception 'failed'; end $$;",
    );
    assert_eq!(snapshot().find_tables("created_by_do", None).len(), 1);

    // Leaves an invalid index.
    let before = snapshot();
    fail("create unique index concurrently invalid_index on duplicated (id);");
    let after = snapshot();
    let has_index = |snapshot: &pgls_catalog::Snapshot| {
        snapshot
            .indexes
            .iter()
            .any(|index| index.name == "invalid_index")
    };
    assert!(!has_index(&before));
    assert!(has_index(&after));
}

/// A workspace with the section markers of a migration tool.
fn section_workspace(tool: MigrationTool) -> (WorkspaceServer, ProjectKey) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(tool),
            ..Default::default()
        }),
        ..Default::default()
    });
    get_test_workspace(Some(conf)).expect("Unable to create test workspace")
}

/// Applies the fixes of the given rules to `content`.
fn fixed(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    content: &str,
    fix_file_mode: FixFileMode,
    rules: &[&str],
) -> String {
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let code = workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key,
            path: path.clone(),
            fix_file_mode,
            only: rules.iter().map(|rule| rule.parse().unwrap()).collect(),
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored")
        .code;
    workspace
        .close_file(crate::workspace::CloseFileParams { project_key, path })
        .expect("Unable to close test file");
    code
}

#[test]
fn test_code_actions_fix_and_suppress_lint_diagnostics() {
    // A dbmate section with `transaction:false` and a single statement runs outside a
    // transaction, where `DROP INDEX CONCURRENTLY` works.
    let (workspace, project_key) = section_workspace(MigrationTool::Dbmate);

    let path = PgLSPath::new("test.sql");
    let content = "-- migrate:up transaction:false\n  drop index users_email_idx;";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let actions = workspace
        .pull_code_actions(crate::features::code_actions::CodeActionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            cursor_position: 37.into(),
            only: vec!["requireConcurrentIndexDeletion".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull code actions")
        .actions;

    let edits: Vec<_> = actions
        .iter()
        .filter_map(|action| match &action.kind {
            CodeActionKind::Edit(edit) => Some((action.title.as_str(), edit)),
            _ => None,
        })
        .collect();
    assert_eq!(edits.len(), 2, "{actions:#?}");

    let (title, fix) = edits[0];
    assert_eq!(title, "Add CONCURRENTLY");
    assert_eq!(fix.applicability, Applicability::Always);
    assert_eq!(
        fix.edits,
        vec![RangeEdit {
            range: TextRange::empty(44.into()),
            new_text: " concurrently".into(),
        }]
    );

    let (title, suppression) = edits[1];
    assert_eq!(
        title,
        "Suppress rule requireConcurrentIndexDeletion for this statement"
    );
    assert_eq!(
        suppression.edits,
        vec![RangeEdit {
            range: TextRange::empty(32.into()),
            new_text: "  -- pgls-ignore requireConcurrentIndexDeletion\n".into(),
        }]
    );
}

#[test]
fn test_no_concurrently_fix_in_a_transaction() {
    // Without section markers, a file with several statements is assumed to run in a
    // transaction, where `DROP INDEX CONCURRENTLY` fails. Only the suppression is offered.
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "select 1;\n  drop index users_email_idx;";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let titles: Vec<_> = workspace
        .pull_code_actions(crate::features::code_actions::CodeActionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            cursor_position: 15.into(),
            only: vec!["requireConcurrentIndexDeletion".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull code actions")
        .actions
        .into_iter()
        .filter(|action| matches!(action.kind, CodeActionKind::Edit(_)))
        .map(|action| action.title)
        .collect();
    assert_eq!(
        titles,
        ["Suppress rule requireConcurrentIndexDeletion for this statement"]
    );
}

/// When the open documents together keep more than the budget, the caches of the least recently
/// used ones are dropped, and recomputed when they are used again.
#[test]
fn document_caches_stay_within_the_budget() {
    let (mut workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    // Each document keeps a parse result for each of its six statements.
    workspace.document_caches = super::document_cache::CacheBudget::new(8);

    let content = "drop table a;\ndrop table b;\ndrop table c;\nselect 1;\nselect 2;\nselect 3;\n";
    let paths = [PgLSPath::new("a.sql"), PgLSPath::new("b.sql")];
    for path in &paths {
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
    }
    let diagnostics = |path: &PgLSPath| {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .len()
    };
    let cached = |path: &PgLSPath| {
        let stats = workspace.document_cache_stats(path).unwrap();
        (stats.parse_results, stats.analysis)
    };

    let expected = diagnostics(&paths[0]);
    assert_eq!(expected, 3);
    assert_eq!(cached(&paths[0]), (6, true));

    // Both documents together keep 12 parse results, so the first one's caches are dropped.
    assert_eq!(diagnostics(&paths[1]), expected);
    assert_eq!(cached(&paths[0]), (0, false));
    assert_eq!(cached(&paths[1]), (6, true));

    // And recomputed when it is used again.
    assert_eq!(diagnostics(&paths[0]), expected);
    assert_eq!(cached(&paths[0]), (6, true));
    assert_eq!(cached(&paths[1]), (0, false));

    workspace
        .close_file(crate::workspace::CloseFileParams {
            project_key,
            path: paths[0].clone(),
        })
        .expect("Unable to close test file");
    assert_eq!(workspace.document_caches.total(), 0);
}

/// Executing a statement parses it, and only it, and charges it to the budget, also when it
/// returns early, like without a database connection.
#[test]
fn executing_a_statement_charges_the_document_caches() {
    let (mut workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    workspace.document_caches = super::document_cache::CacheBudget::new(6);

    let content = "drop table a;\ndrop table b;\ndrop table c;\nselect 1;\nselect 2;\nselect 3;\n";
    let paths = [PgLSPath::new("a.sql"), PgLSPath::new("b.sql")];
    for path in &paths {
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
    }
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: paths[0].clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics");
    assert_eq!(
        workspace
            .document_cache_stats(&paths[0])
            .unwrap()
            .parse_results,
        6
    );

    workspace
        .execute_statement(ExecuteStatementParams {
            project_key,
            path: paths[1].clone(),
            statement_id: StatementId::new("select 3;"),
        })
        .expect("Unable to execute statement");

    // Both documents together keep 7 parse results, so the first one's caches are dropped.
    assert_eq!(
        workspace
            .document_cache_stats(&paths[1])
            .unwrap()
            .parse_results,
        1
    );
    assert_eq!(
        workspace
            .document_cache_stats(&paths[0])
            .unwrap()
            .parse_results,
        0
    );
}

/// Code actions are requested on every cursor move. They reuse the analysis that the
/// diagnostics made until the document or the settings change.
#[test]
fn code_actions_reuse_the_analysis() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "drop table users;".into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let cached = || workspace.document(&path).unwrap().cache().cached_analysis();
    let lint_actions = || {
        workspace
            .pull_code_actions(crate::features::code_actions::CodeActionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                cursor_position: 3.into(),
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull code actions")
            .actions
            .into_iter()
            .filter(|action| matches!(action.kind, CodeActionKind::Edit(_)))
            .map(|action| action.title)
            .collect::<Vec<_>>()
    };

    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics");
    let analysis = cached().expect("the analysis of the diagnostics");
    assert_eq!(
        lint_actions(),
        ["Suppress rule banDropTable for this statement"]
    );
    assert!(Arc::ptr_eq(&analysis, &cached().unwrap()));

    // An edit drops the analysis.
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            version: 2,
            content: "drop table users;\ndrop table posts;".into(),
        })
        .expect("Unable to change test file");
    assert!(cached().is_none());
    assert_eq!(
        lint_actions(),
        ["Suppress rule banDropTable for this statement"]
    );
    let analysis = cached().expect("the analysis of the code actions");

    // So does a change of the settings.
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(
            r#"{"linter": {"rules": {"banDropTable": "off"}}}"#,
        )
        .unwrap(),
    );
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: conf,
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .expect("Unable to update settings");
    assert!(lint_actions().is_empty());
    assert!(!Arc::ptr_eq(&analysis, &cached().unwrap()));
}

#[test]
fn test_fix_file() {
    // goose sends the statements of a `NO TRANSACTION` migration one by one.
    let (workspace, project_key) = section_workspace(MigrationTool::Goose);
    let content = "-- +goose NO TRANSACTION\n-- +goose Up\ndrop index users_email_idx;\n-- pgls-ignore requireConcurrentIndexDeletion\ndrop index users_name_idx;";
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let fix = |fix_file_mode| {
        workspace
            .fix_file(FixFileParams {
                generation: None,
                project_key,
                path: path.clone(),
                fix_file_mode,
                only: vec![
                    "requireConcurrentIndexDeletion".parse().unwrap(),
                    "preferRobustStmts".parse().unwrap(),
                ],
                skip: vec![],
            })
            .expect("Unable to fix file")
            .expect("the file is not ignored")
    };

    // The unsafe `IF EXISTS` fix only applies once `CONCURRENTLY` was added, in a second pass.
    let safe = fix(FixFileMode::SafeFixes);
    assert_eq!(
        safe.code,
        "-- +goose NO TRANSACTION\n-- +goose Up\ndrop index concurrently users_email_idx;\n-- pgls-ignore requireConcurrentIndexDeletion\ndrop index users_name_idx;"
    );
    assert_eq!(safe.fixes_applied, 1);
    assert_eq!(safe.skipped_suggested_fixes, 1);

    let all = fix(FixFileMode::SafeAndUnsafeFixes);
    assert_eq!(
        all.code,
        "-- +goose NO TRANSACTION\n-- +goose Up\ndrop index concurrently if exists users_email_idx;\n-- pgls-ignore requireConcurrentIndexDeletion\ndrop index users_name_idx;"
    );
    assert_eq!(all.fixes_applied, 2);
    assert_eq!(all.skipped_suggested_fixes, 0);
}

/// The passes of `fix_file` edit a document of their own, so the open document keeps what its
/// cache holds for its content.
#[test]
fn test_fix_file_keeps_the_caches_of_the_open_document() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(r#"{"linter": {"rules": {"all": true}}}"#)
            .unwrap(),
    );
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let content = "create table t (a char(10));\ncreate index t_a_idx on t (a);\nselect 1;\n";
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics");
    let before = workspace.document_cache_stats(&path).unwrap();
    assert_eq!(before.parse_results, 3);

    // `char(10)` becomes `varchar(10)`, and then `text` in the next pass.
    let result = workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key,
            path: path.clone(),
            fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
            only: vec![
                "banCharField".parse().unwrap(),
                "preferTextField".parse().unwrap(),
            ],
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored");
    assert_eq!(
        result.code,
        "create table t (a text);\ncreate index t_a_idx on t (a);\nselect 1;\n"
    );
    assert_eq!(result.fixes_applied, 2);
    assert_eq!(workspace.document_cache_stats(&path).unwrap(), before);
}

/// The first pass of `fix_file` analyses the open document, so the diagnostics pulled after a
/// fix that changed nothing, like those of `check --fix`, reuse its analysis.
#[test]
fn test_fix_file_that_fixes_nothing_keeps_its_analysis() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    // `banDropColumn` has no fix.
    let content = "alter table t drop column a;\n";
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let cached = || workspace.document(&path).unwrap().cache().cached_analysis();
    assert!(cached().is_none());

    let result = workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key,
            path: path.clone(),
            fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored");
    assert_eq!(result.code, content);
    assert_eq!(result.fixes_applied, 0);
    let analysis = cached().expect("the first pass analysed the open document");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic
            .category()
            .is_some_and(|category| category.name() == "lint/banDropColumn")
    }));
    assert!(Arc::ptr_eq(&analysis, &cached().unwrap()));
}

#[test]
fn test_no_concurrently_fix_in_a_dbmate_section_with_several_statements() {
    // dbmate sends a section to Postgres as one query, which runs in a transaction block if it
    // has more than one statement.
    let (workspace, project_key) = section_workspace(MigrationTool::Dbmate);
    let content = "-- migrate:up transaction:false\ncreate index users_email_idx on users (email);\ncreate index users_name_idx on users (name);\n";
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeAndUnsafeFixes,
            &["requireConcurrentIndexCreation"]
        ),
        content
    );
}

#[test]
fn test_concurrently_in_a_query_with_several_statements_is_flagged() {
    let flagged = |markers, content| {
        migration_diagnostics(markers, None, content)
            .into_iter()
            .filter(|category| category == "lint/banConcurrentIndexCreationInTransaction")
            .count()
    };
    assert_eq!(
        flagged(
            MigrationTool::Dbmate,
            "-- migrate:up transaction:false\ncreate index concurrently users_email_idx on users (email);\ncreate index concurrently users_name_idx on users (name);\n\n-- migrate:down transaction:false\ndrop index concurrently users_email_idx;\n"
        ),
        2
    );
    // goose sends a `StatementBegin` block as one query, and the other statements one by one.
    assert_eq!(
        flagged(
            MigrationTool::Goose,
            "-- +goose NO TRANSACTION\n-- +goose Up\n-- +goose StatementBegin\ncreate index concurrently users_email_idx on users (email);\ncreate index concurrently users_name_idx on users (name);\n-- +goose StatementEnd\ncreate index concurrently users_age_idx on users (age);\n-- +goose StatementBegin\ndrop index concurrently users_id_idx;\n-- +goose StatementEnd\n"
        ),
        2
    );
}

#[test]
fn test_concurrently_in_a_function_body() {
    // A function runs in the transaction of the statement that calls it, so `CONCURRENTLY`
    // fails in its body.
    let (workspace, project_key) = section_workspace(MigrationTool::Dbmate);
    let content = "-- migrate:up transaction:false\ncreate function add_index() returns void language sql as $$ create index users_email_idx on users (email) $$;\n";
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeAndUnsafeFixes,
            &["requireConcurrentIndexCreation"]
        ),
        content
    );

    let diagnostics = migration_diagnostics(
        MigrationTool::Dbmate,
        None,
        "-- migrate:up transaction:false\ncreate function add_index() returns void language sql as $$ create index concurrently users_email_idx on users (email) $$;\n",
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|category| *category == "lint/banConcurrentIndexCreationInTransaction")
            .count(),
        1,
        "{diagnostics:?}"
    );
}

#[test]
fn statements_of_a_plpgsql_body_get_only_the_transaction_rules() {
    // The body of a PL/pgSQL function runs when it is called, not with the migration, so the
    // migration rules don't look at it. But it runs in the transaction of the statement that
    // calls it, where `CONCURRENTLY` fails, as in a SQL body
    // (`test_concurrently_in_a_function_body`).
    let diagnostics = migration_diagnostics(
        MigrationTool::Dbmate,
        None,
        "-- migrate:up transaction:false\ncreate function add_index() returns void language plpgsql as $$ begin create index concurrently users_email_idx on users (email); end $$;\n",
    );
    assert_eq!(
        diagnostics,
        ["lint/banConcurrentIndexCreationInTransaction".to_string()]
    );
}

/// The statements and expressions of a PL/pgSQL body are typechecked with the function's
/// variables in scope.
#[pgls_test_utils::db_test]
async fn statements_of_a_plpgsql_body_are_typechecked(test_db: PgPool) {
    let content = "create table plpgsql_typecheck_t (a int);
create function plpgsql_typecheck_f(n int) returns int language plpgsql as $$
declare
  total int;
begin
  select count(*) into total from plpgsql_typecheck_t where a = n;
  if total > 0 then
    total := total + n;
  end if;
  return total;
end $$;
";
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    let content = content.replace("where a = n", "where missing = n");
    let diagnostics = typecheck_diagnostics(&test_db, &content);
    let unknown_column: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.category().map(|c| c.name()) == Some("lint/unknownColumn"))
        .collect();
    assert_eq!(unknown_column.len(), 1, "{diagnostics:#?}");
    let span = unknown_column[0].location().span.expect("a span");
    assert_eq!(&content[span], "missing");
}

/// The SQL of a constant `EXECUTE` is typechecked like a statement of the body, without the
/// function's variables: `n` is a column there.
#[pgls_test_utils::db_test]
async fn constant_dynamic_sql_of_a_plpgsql_body_is_typechecked(test_db: PgPool) {
    let content = "create table plpgsql_dynamic_t (a int);
create function plpgsql_dynamic_f(n int) returns void language plpgsql as $$
begin
  execute 'delete from plpgsql_dynamic_t where a = $1' using n;
end $$;
";
    let diagnostics = typecheck_diagnostics(&test_db, content);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    let content = content.replace("where a = $1", "where a = n");
    let diagnostics = typecheck_diagnostics(&test_db, &content);
    let unknown_column: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.category().map(|c| c.name()) == Some("lint/unknownColumn"))
        .collect();
    assert_eq!(unknown_column.len(), 1, "{diagnostics:#?}");
    let span = unknown_column[0].location().span.expect("a span");
    assert_eq!(&content[span], "n");
}

#[test]
fn test_no_concurrently_fix_next_to_an_unparsable_statement() {
    // The file has two statements, even if the second only parses on Postgres 18.
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let content = "create index users_email_idx on users (email);\nalter table users add constraint users_age_check check (age > 0) not enforced;\n";
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeAndUnsafeFixes,
            &["requireConcurrentIndexCreation"]
        ),
        content
    );
}

#[test]
fn test_concurrently_fix_is_unsafe_without_section_markers() {
    // We don't know whether the migration tool runs a file with a single statement in a
    // transaction.
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let content = "create index users_email_idx on users (email);\n";
    let rules = &["requireConcurrentIndexCreation"];
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeFixes,
            rules
        ),
        content
    );
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeAndUnsafeFixes,
            rules
        ),
        "create index concurrently users_email_idx on users (email);\n"
    );
}

/// Statements with psql variables get fixes: the fixed statement is checked with the variables
/// read as parameters, like the statement itself, and they stay as written.
#[test]
fn test_fix_file_fixes_statements_with_psql_variables() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let content = "create index users_tenant_idx on :\"schema\".users (email) where tenant = :'tenant' and plan = $plan;\n";
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeAndUnsafeFixes,
            &["requireConcurrentIndexCreation"]
        ),
        "create index concurrently users_tenant_idx on :\"schema\".users (email) where tenant = :'tenant' and plan = $plan;\n"
    );
}

#[test]
fn test_fix_file_keeps_the_sql_valid_and_is_idempotent() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(r#"{"linter": {"rules": {"all": true}}}"#)
            .unwrap(),
    );
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let content = "create table t (a char(10)[], b timestamp /* local */ without time zone, c json, d varchar /* name */ (20));\nalter table t add constraint t_a check (a is not null);\n";

    // `char(10)` becomes `varchar(10)`, and then `text` in the next pass.
    let once = fixed(
        &workspace,
        project_key,
        content,
        FixFileMode::SafeAndUnsafeFixes,
        &[],
    );
    // The table is created in the same transaction, so the CHECK constraint doesn't need
    // NOT VALID.
    assert_eq!(
        once,
        "create table if not exists t (a text[], b timestamptz /* local */, c jsonb, d text /* name */);\nalter table t add constraint t_a check (a is not null);\n"
    );
    assert!(pgls_query::parse(&once).is_ok());
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            &once,
            FixFileMode::SafeAndUnsafeFixes,
            &[]
        ),
        once
    );
}

#[pgls_test_utils::db_test]
async fn test_no_concurrently_fix_on_partitioned_tables(test_db: PgPool) {
    test_db
        .execute(
            "create table events (id bigint, created_at timestamptz) partition by range (created_at);
             create index events_created_at_idx on events (created_at);
             create table users (id bigint, email text);
             create index users_email_idx on users (email);",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Goose),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    // Postgres can't create or drop the index of a partitioned table concurrently.
    let content = "-- +goose NO TRANSACTION\n-- +goose Up\ncreate index events_id_idx on events (id);\ndrop index events_created_at_idx;\ncreate index users_id_idx on users (id);\ndrop index users_email_idx;\n";
    assert_eq!(
        fixed(
            &workspace,
            project_key,
            content,
            FixFileMode::SafeFixes,
            &[
                "requireConcurrentIndexCreation",
                "requireConcurrentIndexDeletion"
            ]
        ),
        "-- +goose NO TRANSACTION\n-- +goose Up\ncreate index events_id_idx on events (id);\ndrop index events_created_at_idx;\ncreate index concurrently users_id_idx on users (id);\ndrop index concurrently users_email_idx;\n"
    );
}

#[pgls_test_utils::db_test]
async fn test_inlay_hints(test_db: PgPool) {
    test_db
        .execute(
            "create function db_point(x int, y int) returns int language sql as 'select x + y';",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function file_point(a int, b int) returns int language sql as 'select a + b';\nselect db_point(1, y => 2), file_point(3, 4);\nselect db_point(5, 6);\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let second_line = content.find("select").unwrap();
    let third_line = content.rfind("select").unwrap();
    let hints = workspace
        .pull_inlay_hints(PullInlayHintsParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: TextRange::new(
                u32::try_from(second_line).unwrap().into(),
                u32::try_from(third_line).unwrap().into(),
            ),
        })
        .expect("Unable to pull inlay hints")
        .hints;

    let offset_of = |needle: &str| u32::try_from(content.find(needle).unwrap()).unwrap().into();
    assert_eq!(
        hints,
        vec![
            InlayHint {
                offset: offset_of("1, y"),
                label: "x:".into(),
                kind: InlayHintKind::Parameter,
            },
            InlayHint {
                offset: offset_of("3, 4"),
                label: "a:".into(),
                kind: InlayHintKind::Parameter,
            },
            InlayHint {
                offset: offset_of("4)"),
                label: "b:".into(),
                kind: InlayHintKind::Parameter,
            },
        ]
    );
}

#[pgls_test_utils::db_test]
async fn test_semantic_tokens(test_db: PgPool) {
    test_db
        .execute("create table db_items (id int, label text);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create type file_mood as enum ('up', 'down');\n\
        create table file_items (id int, mood file_mood);\n\
        select id from file_items where mood = 'up';\n\
        create function by_id(item_id int) returns text language sql \
        as 'select label from public.db_items where id = item_id';\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let tokens = |range: Option<TextRange>| {
        workspace
            .pull_semantic_tokens(PullSemanticTokensParams {
                generation: None,
                project_key,
                path: path.clone(),
                range,
            })
            .expect("Unable to pull semantic tokens")
            .tokens
            .into_iter()
            .map(|token| (&content[token.range], token.kind))
            .collect::<Vec<_>>()
    };

    // The table and the enum created in the file, the types of the DDL, and the body of the SQL
    // function.
    assert_eq!(
        tokens(None),
        vec![
            ("int", SemanticTokenKind::Type),
            ("file_mood", SemanticTokenKind::Type),
            ("id", SemanticTokenKind::Property),
            ("file_items", SemanticTokenKind::Class),
            ("mood", SemanticTokenKind::Property),
            ("'up'", SemanticTokenKind::EnumMember),
            ("int", SemanticTokenKind::Type),
            ("text", SemanticTokenKind::Type),
            ("label", SemanticTokenKind::Property),
            ("public", SemanticTokenKind::Namespace),
            ("db_items", SemanticTokenKind::Class),
            ("id", SemanticTokenKind::Property),
            ("item_id", SemanticTokenKind::Parameter),
        ]
    );

    // Only the statements that overlap the range.
    let select = content.find("select id").unwrap();
    assert_eq!(
        tokens(Some(TextRange::new(
            u32::try_from(select).unwrap().into(),
            u32::try_from(select + 1).unwrap().into(),
        ))),
        vec![
            ("id", SemanticTokenKind::Property),
            ("file_items", SemanticTokenKind::Class),
            ("mood", SemanticTokenKind::Property),
            ("'up'", SemanticTokenKind::EnumMember),
        ]
    );
}

/// The walk gives the editor features the statements and expressions of PL/pgSQL bodies, with
/// the function's parameters and variables in scope.
#[pgls_test_utils::db_test]
async fn semantic_tokens_of_a_plpgsql_body(test_db: PgPool) {
    test_db
        .execute("create table plpgsql_items (id int, label text);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function label_of(item_id int) returns text language plpgsql as $$
declare
  found_label text;
begin
  select label into found_label from public.plpgsql_items where id = item_id;
  if found_label is null then
    found_label := 'none';
  end if;
  return found_label;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let tokens: Vec<_> = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (&content[token.range], token.kind))
        .collect();
    for expected in [
        ("label", SemanticTokenKind::Property),
        ("public", SemanticTokenKind::Namespace),
        ("plpgsql_items", SemanticTokenKind::Class),
        ("item_id", SemanticTokenKind::Parameter),
        ("found_label", SemanticTokenKind::Variable),
    ] {
        assert!(tokens.contains(&expected), "{expected:?} in {tokens:#?}");
    }
}

#[pgls_test_utils::db_test]
async fn test_hover_shows_resolved_references(test_db: PgPool) {
    test_db
        .execute(
            "create function db_pick(i int) returns int language sql as 'select i';
             create function db_pick(t text) returns text language sql as 'select t';
             create table hover_items (id int, label text);
             create table hover_tags (id int, label text);",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function file_pick(i int) returns int language sql as 'select i';\n\
        create function file_pick(t text) returns text language sql as 'select t';\n\
        select db_pick(1), file_pick('a'::text);\n\
        create function item_label(item_id int) returns text language sql\n\
        as 'select label from hover_items where id = item_id';\n\
        select t.label from hover_items i join hover_tags t on t.id = i.id;\n\
        select label as ambiguous from hover_items, hover_tags;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content") + 2;
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    // Only the overload the call resolves to.
    let blocks = hover("db_pick(1)");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.db_pick(i integer) → integer"));

    // Functions created earlier in the file.
    let blocks = hover("file_pick('a'");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(
        blocks[0].contains("public.file_pick(t text) → text"),
        "{blocks:?}"
    );

    // A column in the body of a SQL function.
    let blocks = hover("label from hover_items");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.hover_items.label"));

    // The column of the joined table, by its alias.
    let blocks = hover("label from hover_items i");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.hover_tags.label"));

    // Without a unique reference, hover falls back to the columns with the hovered name.
    let blocks = hover("label as ambiguous");
    assert_eq!(blocks.len(), 2, "{blocks:?}");
}

/// `DO`, `CALL`, and statements that don't parse have effects the catalog can't follow. The linter
/// treats everything after them as unknown, but hints, tokens, and hover keep working.
#[pgls_test_utils::db_test]
async fn test_editor_features_after_unmodelled_statements(test_db: PgPool) {
    test_db
        .execute("create procedure db_proc(p int, label text) language sql as 'select 1';")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create type file_mood as enum ('up', 'down');\n\
        create table file_items (id int, mood file_mood);\n\
        create function file_point(a int, b int) returns int language sql as 'select a + b';\n\
        create table broken (id int,);\n\
        do $$ begin raise notice 'x'; end $$;\n\
        call db_proc(1, 'x');\n\
        select file_point(2, 3) from file_items where mood = 'up';\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let call = content.find("call").unwrap();
    let range = TextRange::new(
        u32::try_from(call).unwrap().into(),
        pgls_text_size::TextSize::of(content),
    );
    let hints = workspace
        .pull_inlay_hints(PullInlayHintsParams {
            generation: None,
            project_key,
            path: path.clone(),
            range,
        })
        .expect("Unable to pull inlay hints")
        .hints
        .into_iter()
        .map(|hint| (usize::from(hint.offset), hint.label))
        .collect::<Vec<_>>();
    let offset_of = |needle: &str| content.find(needle).unwrap();
    assert_eq!(
        hints,
        vec![
            (offset_of("1, 'x'"), "p:".to_string()),
            (offset_of("'x');"), "label:".to_string()),
            (offset_of("2, 3"), "a:".to_string()),
            (offset_of("3)"), "b:".to_string()),
        ]
    );

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: Some(range),
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (&content[token.range], token.kind))
        .collect::<Vec<_>>();
    assert_eq!(
        tokens,
        vec![
            ("db_proc", SemanticTokenKind::Function),
            ("file_point", SemanticTokenKind::Function),
            ("file_items", SemanticTokenKind::Class),
            ("mood", SemanticTokenKind::Property),
            ("'up'", SemanticTokenKind::EnumMember),
        ]
    );

    let blocks = workspace
        .on_hover(OnHoverParams {
            generation: None,
            project_key,
            path: path.clone(),
            position: u32::try_from(offset_of("db_proc") + 2).unwrap().into(),
        })
        .expect("Unable to hover")
        .markdown_blocks;
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.db_proc"), "{blocks:?}");
}

/// Hover shows the objects as the statement sees them: created earlier in the file, changed by
/// the file, or unchanged in the database, also after the file changes.
#[pgls_test_utils::db_test]
async fn hover_follows_the_ddl_before_the_statement(test_db: PgPool) {
    test_db
        .execute(
            "create table hover_db_items (id int);
             create table hover_db_tags (id int);",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let statements = "alter table hover_db_items add column extra int;\n\
        select id from hover_file_items;\n\
        select extra from hover_db_items;\n\
        select id from hover_db_tags;\n";
    let hover = |content: &str, version: i32, needle: &str| {
        if version == 1 {
            workspace
                .open_file(OpenFileParams {
                    project_key,
                    path: path.clone(),
                    content: content.into(),
                    version,
                })
                .map(drop)
        } else {
            workspace
                .change_file(crate::workspace::ChangeFileParams {
                    project_key,
                    path: path.clone(),
                    content: content.into(),
                    version,
                })
                .map(drop)
        }
        .expect("Unable to update test file");
        let offset = content.find(needle).expect("needle in content") + 2;
        let blocks = workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks;
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        blocks.into_iter().next().unwrap()
    };

    let content = format!("create table hover_file_items (id int);\n{statements}");
    let block = hover(&content, 1, "hover_file_items;");
    assert!(block.contains("- id: int4"), "{block}");
    assert!(!block.contains("- name"), "{block}");
    // A table of the database that the file changed.
    let block = hover(&content, 1, "hover_db_items;");
    assert!(block.contains("- extra: int4"), "{block}");
    // A table of the database that the file didn't change.
    let block = hover(&content, 1, "hover_db_tags;");
    assert!(block.contains("public.hover_db_tags"), "{block}");

    // The statements before the hovered one changed.
    let content = format!("create table hover_file_items (id int, name text);\n{statements}");
    let block = hover(&content, 2, "hover_file_items;");
    assert!(block.contains("- name: text"), "{block}");
}

/// Hover and semantic tokens know the parameters and variables of a PL/pgSQL function: where its
/// statements use them, and where it declares them.
#[pgls_test_utils::db_test]
async fn hover_and_semantic_tokens_of_plpgsql_variables(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function hover_totals(customer int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  for i in 1..customer loop
    total := total + i;
  end loop;
  return total;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        let blocks = workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks;
        assert_eq!(blocks.len(), 1, "{needle}: {blocks:?}");
        blocks.into_iter().next().unwrap()
    };

    // A variable in a statement of the body, and where it is declared, with its type as written.
    for needle in ["total + i", "total int"] {
        let block = hover(needle);
        assert!(block.contains("`total`"), "{block}");
        assert!(block.contains("int - variable"), "{block}");
        assert!(block.contains("line 3 of function hover_totals"), "{block}");
    }
    let block = hover("i;\n");
    assert!(block.contains("int4 - loop variable"), "{block}");
    let block = hover("customer loop");
    assert!(block.contains("int4 - parameter"), "{block}");
    assert!(block.contains("$1 of function hover_totals"), "{block}");

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .filter(|token| usize::from(token.range.start()) > content.find("$$").unwrap())
        .map(|token| (&content[token.range], token.kind))
        .collect::<Vec<_>>();
    // Also the target of the assignment and the variable of `RETURN total`, which PL/pgSQL
    // doesn't keep as an expression.
    assert_eq!(
        tokens,
        vec![
            ("total", SemanticTokenKind::Variable),
            ("i", SemanticTokenKind::Variable),
            ("customer", SemanticTokenKind::Parameter),
            ("total", SemanticTokenKind::Variable),
            ("total", SemanticTokenKind::Variable),
            ("i", SemanticTokenKind::Variable),
            ("total", SemanticTokenKind::Variable),
        ]
    );
}

/// Hover and semantic tokens know the names that PL/pgSQL statements name without an expression
/// for them: the targets of assignments, `INTO`, `FETCH` and `GET DIAGNOSTICS`, and the variable of
/// `RETURN x`, also as a label-qualified name, an alias, or the record of a field.
#[pgls_test_utils::db_test]
async fn hover_and_semantic_tokens_of_plpgsql_statement_targets(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create table target_items (id int, price int);
create function targets(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  r record;
  t alias for total;
  c cursor for select id from target_items;
  counted int;
begin
  total := n;
  blk.total = total + 1;
  t := 2;
  n := n + 1;
  select sum(price) into total from target_items;
  insert into target_items values (1) returning id into total;
  execute 'select 1' into strict total;
  for r in select * from target_items loop
    r.price := 1;
  end loop;
  open c;
  fetch c into total;
  close c;
  get diagnostics counted = row_count;
  return total;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    let hovers = [
        // Assignments, also to a label-qualified name, an alias and a parameter.
        ("total := n", "**`total`**"),
        ("total = total", "**`total`**"),
        ("t := 2", "**`total`**"),
        ("n := n", "int4 - parameter"),
        // `INTO` in the middle of a query, which blanks it, and at its end.
        ("total from target_items", "**`total`**"),
        ("total;\n  execute", "**`total`**"),
        ("total;\n  for", "**`total`**"),
        // The record of a field.
        ("r.price", "record - variable"),
        ("total;\n  close", "**`total`**"),
        ("counted =", "**`counted`**"),
        ("total;\nend", "**`total`**"),
    ];
    let missing_hovers: Vec<_> = hovers
        .into_iter()
        .filter_map(|(needle, expected)| {
            let blocks = hover(needle);
            (blocks.len() != 1 || !blocks[0].contains(expected)).then_some((needle, blocks))
        })
        .collect();

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (usize::from(token.range.start()), token.kind))
        .collect::<Vec<_>>();
    let expected = [
        ("total := n", SemanticTokenKind::Variable),
        ("blk.total", SemanticTokenKind::Namespace),
        ("total = total", SemanticTokenKind::Variable),
        ("t := 2", SemanticTokenKind::Variable),
        ("n := n", SemanticTokenKind::Parameter),
        ("total from target_items", SemanticTokenKind::Variable),
        ("total;\n  execute", SemanticTokenKind::Variable),
        ("total;\n  for", SemanticTokenKind::Variable),
        ("r.price", SemanticTokenKind::Variable),
        ("total;\n  close", SemanticTokenKind::Variable),
        ("counted =", SemanticTokenKind::Variable),
        ("total;\nend", SemanticTokenKind::Variable),
    ];
    let missing: Vec<_> = expected
        .into_iter()
        .filter(|(needle, kind)| {
            let offset = content.find(needle).expect("needle in content");
            !tokens.contains(&(offset, *kind))
        })
        .collect();
    assert!(
        missing_hovers.is_empty() && missing.is_empty(),
        "hovers: {missing_hovers:#?}\ntokens: {missing:?} not in {tokens:?}"
    );
}

/// Hover and semantic tokens know the cursors that `OPEN`, `FETCH`, `MOVE`, `CLOSE` and `FOR`
/// loops name, and the names and targets of `ALIAS FOR` declarations.
#[pgls_test_utils::db_test]
async fn hover_and_semantic_tokens_of_plpgsql_cursors_and_aliases(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create table cursor_items (id int, price int);
create function cursors(n int, rc refcursor) returns int language plpgsql as $$
<<blk>>
declare
  c cursor (p int) for select id from cursor_items where id > p;
  total int := 0;
  a alias for $1;
  t alias for blk.total;
begin
  open c(1);
  fetch c into total;
  fetch next from blk.c into total;
  move relative 2 in c;
  close c;
  for item in c(2) loop
    total := total + item.id;
  end loop;
  open rc for select 1;
  close rc;
  t := a;
  return total;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    let hovers = [
        // The cursors of `OPEN`, `FETCH`, `MOVE`, `CLOSE` and a `FOR` loop, also qualified.
        ("c(1)", "**`c`**"),
        ("c into total;\n  fetch", "**`c`**"),
        ("c into total;\n  move", "**`c`**"),
        ("c;\n  close", "**`c`**"),
        ("c;\n  for", "**`c`**"),
        ("c(2)", "**`c`**"),
        // A `refcursor` parameter.
        ("rc for", "refcursor - parameter"),
        ("rc;", "refcursor - parameter"),
        // An alias and its target, of a parameter by number and of a variable by its label.
        ("a alias", "int4 - parameter"),
        ("$1;", "int4 - parameter"),
        ("t alias", "**`total`**"),
        ("total;\nbegin", "**`total`**"),
    ];
    let missing_hovers: Vec<_> = hovers
        .into_iter()
        .filter_map(|(needle, expected)| {
            let blocks = hover(needle);
            (blocks.len() != 1 || !blocks[0].contains(expected)).then_some((needle, blocks))
        })
        .collect();

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (usize::from(token.range.start()), token.kind))
        .collect::<Vec<_>>();
    let expected = [
        ("c(1)", SemanticTokenKind::Variable),
        ("c into total;\n  fetch", SemanticTokenKind::Variable),
        ("blk.c", SemanticTokenKind::Namespace),
        ("c into total;\n  move", SemanticTokenKind::Variable),
        ("c;\n  close", SemanticTokenKind::Variable),
        ("c;\n  for", SemanticTokenKind::Variable),
        ("c(2)", SemanticTokenKind::Variable),
        ("rc for", SemanticTokenKind::Parameter),
        ("rc;", SemanticTokenKind::Parameter),
        ("a alias", SemanticTokenKind::Parameter),
        ("$1;", SemanticTokenKind::Parameter),
        ("t alias", SemanticTokenKind::Variable),
        ("blk.total", SemanticTokenKind::Namespace),
        ("total;\nbegin", SemanticTokenKind::Variable),
    ];
    let missing: Vec<_> = expected
        .into_iter()
        .filter(|(needle, kind)| {
            let offset = content.find(needle).expect("needle in content");
            !tokens.contains(&(offset, *kind))
        })
        .collect();
    assert!(
        missing_hovers.is_empty() && missing.is_empty(),
        "hovers: {missing_hovers:#?}\ntokens: {missing:?} not in {tokens:?}"
    );
}

/// The fields of records, in expressions and as targets, have hover with their column and type,
/// and a token: of a `%ROWTYPE` variable, a domain over a composite type, a composite
/// parameter, and `NEW` and `OLD` of a trigger function whose trigger is in the database.
#[pgls_test_utils::db_test]
async fn hover_and_semantic_tokens_of_plpgsql_record_fields(test_db: PgPool) {
    test_db
        .execute(
            "create table field_items (id int, price int);
            create function touch() returns trigger language plpgsql as $$ begin return new; end $$;
            create trigger touch before update on field_items
              for each row execute function touch();",
        )
        .await
        .expect("setup sql failed");
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create type field_pair as (left_part int, right_part text);
create domain field_item_row as field_items;
create function fields(p field_pair) returns int language plpgsql as $$
declare
  it field_items%rowtype;
  d field_item_row;
  total int;
begin
  total := it.price + p.left_part + d.id;
  it.price := 1;
  p.right_part := 'x';
  d.id := 2;
  return total;
end $$;
create or replace function touch() returns trigger language plpgsql as $$
begin
  new.price := old.price + 1;
  return new;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    let hovers = [
        // In expressions.
        ("price + p", "`public.field_items.price`"),
        ("left_part + d", "`field_pair.left_part`"),
        ("id;\n  it.price", "`public.field_items.id`"),
        ("price + 1", "`public.field_items.price`"),
        // As targets.
        ("price := 1", "`public.field_items.price`"),
        ("right_part := ", "`field_pair.right_part`"),
        ("id := 2", "`public.field_items.id`"),
        ("price := old", "`public.field_items.price`"),
    ];
    let missing_hovers: Vec<_> = hovers
        .into_iter()
        .filter_map(|(needle, expected)| {
            let blocks = hover(needle);
            (blocks.len() != 1 || !blocks[0].contains(expected)).then_some((needle, blocks))
        })
        .collect();
    // With the type of the field.
    let types = [
        ("left_part + d", "int4"),
        ("right_part := ", "text"),
        ("price := old", "int4"),
    ];
    let missing_types: Vec<_> = types
        .into_iter()
        .filter_map(|(needle, expected)| {
            let blocks = hover(needle);
            (!blocks.iter().any(|block| block.contains(expected))).then_some((needle, blocks))
        })
        .collect();

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (usize::from(token.range.start()), token.kind))
        .collect::<Vec<_>>();
    let expected = [
        ("it.price +", SemanticTokenKind::Variable),
        ("price + p", SemanticTokenKind::Property),
        ("p.left_part", SemanticTokenKind::Parameter),
        ("left_part + d", SemanticTokenKind::Property),
        ("id;\n  it.price", SemanticTokenKind::Property),
        ("it.price := 1", SemanticTokenKind::Variable),
        ("price := 1", SemanticTokenKind::Property),
        ("right_part := ", SemanticTokenKind::Property),
        ("id := 2", SemanticTokenKind::Property),
        ("new.price", SemanticTokenKind::Variable),
        ("price := old", SemanticTokenKind::Property),
        ("old.price", SemanticTokenKind::Variable),
        ("price + 1", SemanticTokenKind::Property),
    ];
    let missing: Vec<_> = expected
        .into_iter()
        .filter(|(needle, kind)| {
            let offset = content.find(needle).expect("needle in content");
            !tokens.contains(&(offset, *kind))
        })
        .collect();
    assert!(
        missing_hovers.is_empty() && missing_types.is_empty() && missing.is_empty(),
        "hovers: {missing_hovers:#?}\ntypes: {missing_types:#?}\ntokens: {missing:?} not in {tokens:?}"
    );
}

/// Labels have hover and a token where they are declared and wherever they are referenced. The
/// function returns `void`, so PL/pgSQL wraps its labelled block in one of its own.
#[pgls_test_utils::db_test]
async fn hover_and_semantic_tokens_of_plpgsql_labels(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function labels(n int) returns void language plpgsql as $$
<<top>>
declare
  total int := 0;
begin
  <<scan>>
  for i in 1..n loop
    exit scan when top.total > 10;
    top.total := i;
  end loop scan;
end top $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks
    };
    let labels = [
        ("top>>", "**`top`**", "label of a block"),
        ("scan>>", "**`scan`**", "label of a loop"),
        ("scan when", "**`scan`**", "label of a loop"),
        ("top.total >", "**`top`**", "label of a block"),
        ("top.total :=", "**`top`**", "label of a block"),
        ("scan;", "**`scan`**", "label of a loop"),
        ("top $$", "**`top`**", "label of a block"),
    ];
    let missing_hovers: Vec<_> = labels
        .iter()
        .filter_map(|(needle, name, kind)| {
            let blocks = hover(needle);
            (blocks.len() != 1 || !blocks[0].contains(name) || !blocks[0].contains(kind))
                .then_some((needle, blocks))
        })
        .collect();

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key,
            path: path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (usize::from(token.range.start()), token.kind))
        .collect::<Vec<_>>();
    let missing: Vec<_> = labels
        .iter()
        .filter(|(needle, ..)| {
            let offset = content.find(needle).expect("needle in content");
            !tokens.contains(&(offset, SemanticTokenKind::Namespace))
        })
        .collect();
    assert!(
        missing_hovers.is_empty() && missing.is_empty(),
        "hovers: {missing_hovers:#?}\ntokens: {missing:?} not in {tokens:?}"
    );
}

/// Hover knows the variables of a `DO` block, an anonymous function without parameters.
#[pgls_test_utils::db_test]
async fn hover_of_variables_in_a_do_block(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "do $$
declare
  total int := 0;
begin
  total := total + 1;
  raise notice '%', total;
end $$;
";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    for needle in ["total + 1", "total;"] {
        let offset = content.find(needle).expect("needle in content");
        let blocks = workspace
            .on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks;
        assert_eq!(blocks.len(), 1, "{needle}: {blocks:?}");
        let block = &blocks[0];
        assert!(block.contains("`total`"), "{block}");
        assert!(block.contains("int - variable"), "{block}");
    }
}

/// Hover and code actions on a file with thousands of statements, on a thread with the 2 MiB
/// stack of the language server's tokio workers. They used to recurse once per statement before
/// or after the cursor and overflow the stack, which aborts the server.
#[pgls_test_utils::db_test]
async fn hover_and_code_actions_on_long_files(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = format!(
        "create table long_file_items (id int);\n{}",
        "select id from long_file_items;\n".repeat(5_000)
    );
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");

    let first = u32::try_from(content.find("id from").unwrap()).unwrap();
    let last = u32::try_from(content.rfind("id from").unwrap()).unwrap();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(scope, || {
                for position in [first, last] {
                    let blocks = workspace
                        .on_hover(OnHoverParams {
                            generation: None,
                            project_key,
                            path: path.clone(),
                            position: position.into(),
                        })
                        .expect("Unable to hover")
                        .markdown_blocks;
                    assert_eq!(blocks.len(), 1, "{blocks:?}");
                    assert!(
                        blocks[0].contains("public.long_file_items.id"),
                        "{blocks:?}"
                    );

                    let actions = workspace
                        .pull_code_actions(crate::features::code_actions::CodeActionsParams {
                            generation: None,
                            project_key,
                            path: path.clone(),
                            cursor_position: position.into(),
                            only: vec![],
                            skip: vec![],
                        })
                        .expect("Unable to pull code actions")
                        .actions;
                    let executes: Vec<_> = actions
                        .iter()
                        .filter(|action| action.title.starts_with("Execute Statement"))
                        .collect();
                    assert_eq!(executes.len(), 1, "{actions:#?}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    });
}

#[pgls_test_utils::db_test]
async fn test_code_actions_expand_star(test_db: PgPool) {
    test_db
        .execute(r#"create table star_items (id int, "Label" text);"#)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create table star_tags (id int, item_id int, \"select\" text);\n\
        select * from star_items i join star_tags t on t.item_id = i.id;\n\
        select t.* from star_tags t where id > 0;\n\
        create function all_items() returns setof star_items language sql\n\
        as 'select * from star_items';\n\
        create table größen (größe int, \"Ölstand\" int, \"Café\" int);\n\
        select * from größen;\n\
        select count(*) /* * */ from größen;\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let expand_actions = |needle: &str| {
        let offset = content.find(needle).expect("needle in content");
        workspace
            .pull_code_actions(crate::features::code_actions::CodeActionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                cursor_position: u32::try_from(offset).unwrap().into(),
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull code actions")
            .actions
            .into_iter()
            .filter_map(|action| match action.kind {
                CodeActionKind::Edit(edit) if edit.rule.is_none() => Some((action.title, edit)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let range_of = |needle: &str| {
        let start = content.find(needle).expect("needle in content");
        TextRange::at(
            u32::try_from(start).unwrap().into(),
            u32::try_from(needle.len()).unwrap().into(),
        )
    };

    // The columns of a table of the database and of one created in the file, qualified since
    // there are two FROM items. After a dot, the keyword `select` needs no quotes.
    let actions = expand_actions("* from star_items");
    assert_eq!(actions.len(), 1, "{actions:?}");
    let (title, edit) = &actions[0];
    assert_eq!(title, "Expand `*` into its columns");
    assert_eq!(
        edit.category,
        ActionCategory::Refactor(RefactorKind::Rewrite)
    );
    assert_eq!(
        edit.edits,
        vec![RangeEdit {
            range: range_of("*"),
            new_text: r#"i.id, i."Label", t.id, t.item_id, t.select"#.into(),
        }]
    );

    // `t.*`, with the cursor on its qualifier.
    let actions = expand_actions("t.* from");
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert_eq!(actions[0].0, "Expand `t.*` into its columns");
    assert_eq!(
        actions[0].1.edits,
        vec![RangeEdit {
            range: range_of("t.*"),
            new_text: r#"t.id, t.item_id, t.select"#.into(),
        }]
    );

    // In the body of a SQL function.
    let actions = expand_actions("* from star_items'");
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert_eq!(
        actions[0].1.edits,
        vec![RangeEdit {
            range: TextRange::at(range_of("* from star_items'").start(), 1.into()),
            new_text: r#"id, "Label""#.into(),
        }]
    );

    // Names that aren't ASCII aren't quoted, unless they have upper case ASCII letters.
    let actions = expand_actions("* from größen;");
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert_eq!(actions[0].1.edits[0].new_text, r#"größe, Ölstand, "Café""#);

    // Nothing to expand elsewhere.
    assert!(expand_actions("where id").is_empty());
    assert!(expand_actions("*) /*").is_empty());
    assert!(expand_actions("* */").is_empty());
}

/// In `'...'`, `E'...'` and `U&'...'` bodies, whose text isn't the source text, the `*` is
/// replaced at its place in the file, also after escapes, and the columns are written as the body
/// quotes them. A `$$` body takes them as they are.
#[pgls_test_utils::db_test]
async fn test_code_actions_expand_star_in_quoted_bodies(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = r#"create table star_quoted (id int, "Mixed Case" text, "it's" text, "a\b" text, "c!d" text);
create function quoted_sql() returns setof record language sql
as 'select ''x'' as tag, * from star_quoted';
create function quoted_plpgsql() returns void language plpgsql as '
declare
  label text := ''a'';
begin
  perform ''b'' || label, * from star_quoted;
end';
create function escaped_plpgsql() returns void language plpgsql as E'
begin
  perform \'c\', * from star_quoted;
end';
create function unicode_plpgsql() returns void language plpgsql as U&'
begin
  perform ''\00e9'', * from star_quoted;
end';
create function uescape_plpgsql() returns void language plpgsql as U&'
begin
  perform ''!00e9'', * from star_quoted;
end' uescape '!';
create function dollar_plpgsql() returns void language plpgsql as $$
begin
  perform 'd', * from star_quoted;
end $$;
"#;
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    // The edits of the actions on the `*` after `before`.
    let expand_edits = |before: &str| {
        let star = content.find(before).expect("needle in content") + before.len();
        assert_eq!(&content[star..star + 1], "*");
        let edits = workspace
            .pull_code_actions(crate::features::code_actions::CodeActionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                cursor_position: u32::try_from(star).unwrap().into(),
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull code actions")
            .actions
            .into_iter()
            .filter_map(|action| match action.kind {
                CodeActionKind::Edit(edit) if edit.rule.is_none() => Some(edit.edits),
                _ => None,
            })
            .collect::<Vec<_>>();
        let range = TextRange::at(u32::try_from(star).unwrap().into(), 1.into());
        (edits, range)
    };

    let (edits, range) = expand_edits("''x'' as tag, ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it''s", "a\b", "c!d""#.into(),
        }]]
    );
    let (edits, range) = expand_edits("''b'' || label, ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it''s", "a\b", "c!d""#.into(),
        }]]
    );
    let (edits, range) = expand_edits(r"\'c\', ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it''s", "a\\b", "c!d""#.into(),
        }]]
    );
    let (edits, range) = expand_edits(r"''\00e9'', ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it''s", "a\\b", "c!d""#.into(),
        }]]
    );
    let (edits, range) = expand_edits("''!00e9'', ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it''s", "a\b", "c!!d""#.into(),
        }]]
    );
    let (edits, range) = expand_edits("'d', ");
    assert_eq!(
        edits,
        [vec![RangeEdit {
            range,
            new_text: r#"id, "Mixed Case", "it's", "a\b", "c!d""#.into(),
        }]]
    );
}

#[pgls_test_utils::db_test]
async fn test_inlay_hints_follow_migration_sections(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Dbmate),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("20250301120000_migration.sql");
    let content = "-- migrate:up\n\
        create function up_point(x int, y int) returns int language sql as 'select x + y';\n\
        -- migrate:down\n\
        create function down_point(a int, b int) returns int language sql as 'select a + b';\n\
        select up_point(1, 2), down_point(3, 4);\n\
        -- migrate:up\n\
        select up_point(5, 6), down_point(7, 8);\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let hints = workspace
        .pull_inlay_hints(PullInlayHintsParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: TextRange::new(0.into(), u32::try_from(content.len()).unwrap().into()),
        })
        .expect("Unable to pull inlay hints")
        .hints;

    // The down section sees the up section before it, and its own changes don't carry into the
    // next up section.
    let labels: Vec<_> = hints
        .iter()
        .map(|hint| {
            let offset = usize::from(hint.offset);
            format!("{}{}", hint.label, &content[offset..offset + 1])
        })
        .collect();
    assert_eq!(labels, ["x:1", "y:2", "a:3", "b:4", "x:5", "y:6"]);
}

#[test]
fn test_section_marker_problems_are_reported() {
    let content =
        "create table t (id int);\n-- migrate:up\nselect 1;\n-- Migrate:Down\nselect 2;\n";
    let categories = migration_diagnostics(MigrationTool::Dbmate, None, content);
    assert_eq!(
        categories
            .iter()
            .filter(|category| *category == "migrations/sectionMarkers")
            .count(),
        2,
        "{categories:?}"
    );
}

#[test]
fn test_non_transactional_statement_in_a_function_body() {
    // A function runs in the transaction of the statement that calls it.
    let categories = migration_diagnostics(
        MigrationTool::Dbmate,
        None,
        "-- migrate:up transaction:false\ncreate function clean_up() returns void language sql as $$ vacuum users $$;\n",
    );
    assert_eq!(
        categories
            .iter()
            .filter(|category| *category == "lint/banNonTransactionalStatementInTransaction")
            .count(),
        1,
        "{categories:?}"
    );
}

/// The edit of the action that suppresses `rule` at `cursor`, and the lint diagnostics of `rule`
/// that are left once it is applied.
fn suppress(content: &str, cursor: usize, rule: &str) -> (RangeEdit, usize) {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let actions = workspace
        .pull_code_actions(crate::features::code_actions::CodeActionsParams {
            generation: None,
            project_key,
            path: path.clone(),
            cursor_position: u32::try_from(cursor).unwrap().into(),
            only: vec![rule.parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull code actions")
        .actions;
    let edit = actions
        .into_iter()
        .find_map(|action| match action.kind {
            CodeActionKind::Edit(edit) if action.title.starts_with("Suppress rule") => {
                Some(edit.edits.into_iter().next().unwrap())
            }
            _ => None,
        })
        .expect("expected a suppression action");

    let mut suppressed = content.to_string();
    assert!(edit.apply(&mut suppressed), "{edit:?}");
    let path = PgLSPath::new("suppressed.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: suppressed,
            version: 1,
        })
        .expect("Unable to open test file");
    let left = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![rule.parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == format!("lint/{rule}"))
        })
        .count();
    (edit, left)
}

#[test]
fn test_suppression_goes_above_the_statement() {
    // The diagnostic is on the third line of the statement.
    let long = "a".repeat(70);
    let content =
        format!("select 1;\n  create table users (\n    id bigint,\n    {long} text\n  );\n");
    let (edit, left) = suppress(
        &content,
        content.find(&long).unwrap() + 1,
        "identifierTooLong",
    );
    assert_eq!(
        edit,
        RangeEdit {
            range: TextRange::empty(10.into()),
            new_text: "  -- pgls-ignore identifierTooLong\n".into(),
        }
    );
    assert_eq!(left, 0);
}

#[test]
fn test_suppression_of_a_statement_in_a_function_body() {
    let content =
        "create function drop_users() returns void language sql\nas $$\n  drop table users;\n$$;\n";
    let (edit, left) = suppress(content, content.find("drop table").unwrap(), "banDropTable");
    assert_eq!(
        edit,
        RangeEdit {
            range: TextRange::empty(0.into()),
            new_text: "-- pgls-ignore banDropTable\n".into(),
        }
    );
    assert_eq!(left, 0);
}

#[test]
fn test_suppression_of_a_statement_in_the_middle_of_a_line() {
    let content = "  select 1; drop table users;\n";
    let (edit, left) = suppress(content, content.find("drop").unwrap(), "banDropTable");
    assert_eq!(
        edit,
        RangeEdit {
            range: TextRange::new(11.into(), 12.into()),
            new_text: "\n  -- pgls-ignore banDropTable\n  ".into(),
        }
    );
    assert_eq!(left, 0);
}

#[test]
fn test_suppression_keeps_crlf_line_endings() {
    let content = "select 1;\r\ndrop table users;\r\n";
    let (edit, left) = suppress(content, 13, "banDropTable");
    assert_eq!(edit.new_text, "-- pgls-ignore banDropTable\r\n");
    assert_eq!(left, 0);
}

#[test]
fn test_suppression_keeps_lone_cr_line_endings() {
    // A lone `\r` ends a line, as in the LSP, also for the suppression comment.
    let content = "select 1;\rdrop table users;\r";
    let (edit, left) = suppress(content, 12, "banDropTable");
    assert_eq!(
        edit,
        RangeEdit {
            range: TextRange::empty(10.into()),
            new_text: "-- pgls-ignore banDropTable\r".into(),
        }
    );
    assert_eq!(left, 0);
}

/// A project of a workspace, set up like the language server does it.
struct TestProject {
    workspace: Rc<WorkspaceServer>,
    project_key: ProjectKey,
}

impl TestProject {
    /// A project at `root`, with the configuration file at or above it as its root settings and
    /// every configuration file below it as nested settings. Returns the folders of the nested
    /// settings.
    fn new(fs: &DynRef<'_, dyn FileSystem>, root: &Path) -> (Self, Vec<PathBuf>) {
        let project = Self::without_nested_configurations(fs, root);
        let directories = project.apply_nested_configurations(fs, root);
        (project, directories)
    }

    /// A project at `root`, with the configuration file at or above it as its root settings.
    fn without_nested_configurations(fs: &DynRef<'_, dyn FileSystem>, root: &Path) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(root.to_path_buf()),
                real_path: None,
            })
            .unwrap();
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration: load_configuration(
                    fs,
                    ConfigurationPathHint::FromWorkspace(root.to_path_buf()),
                )
                .unwrap()
                .configuration,
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: Some(root.to_path_buf()),
                replace: false,
            })
            .unwrap();

        Self {
            workspace: Rc::new(workspace),
            project_key,
        }
    }

    /// Applies the configuration files the search finds. Returns their folders and whether the
    /// search was incomplete.
    fn search(
        &self,
        fs: &DynRef<'_, dyn FileSystem>,
        search: NestedConfigurationSearch,
    ) -> (Vec<PathBuf>, Option<IncompleteSearch>) {
        let nested = apply_nested_configurations(
            &*self.workspace,
            fs,
            self.project_key,
            search,
            &ConfigurationLayers::default(),
        )
        .unwrap();
        let directories = nested
            .configurations
            .into_iter()
            .map(|nested| nested.directory)
            .collect();
        (directories, nested.incomplete)
    }

    /// Another project of the same workspace.
    fn other(&self, project_key: ProjectKey) -> Self {
        Self {
            workspace: Rc::clone(&self.workspace),
            project_key,
        }
    }

    /// Applies the configuration files below `root`, which have to load. Returns their folders.
    fn apply_nested_configurations(
        &self,
        fs: &DynRef<'_, dyn FileSystem>,
        root: &Path,
    ) -> Vec<PathBuf> {
        apply_nested_configurations(
            &*self.workspace,
            fs,
            self.project_key,
            NestedConfigurationSearch::new(root),
            &ConfigurationLayers::default(),
        )
        .unwrap()
        .configurations
        .into_iter()
        .map(|nested| {
            assert!(nested.result.is_ok(), "{:?}", nested.result);
            nested.directory
        })
        .collect()
    }

    /// The severities of the `banDropColumn` diagnostics of a file with a `DROP COLUMN`.
    fn severities(&self, path: impl AsRef<Path>) -> Vec<Severity> {
        self.severities_of(path, "alter table users drop column name;")
    }

    /// The severities of the `banDropColumn` diagnostics of a file with the given content.
    fn severities_of(&self, path: impl AsRef<Path>, content: &str) -> Vec<Severity> {
        self.diagnostics_of(path, content)
            .iter()
            .filter(|diagnostic| {
                diagnostic
                    .category()
                    .is_some_and(|category| category.name() == "lint/banDropColumn")
            })
            .map(|diagnostic| diagnostic.severity())
            .collect()
    }

    /// The diagnostics of a file with the given content.
    fn diagnostics_of(
        &self,
        path: impl AsRef<Path>,
        content: &str,
    ) -> Vec<pgls_diagnostics::serde::Diagnostic> {
        let path = PgLSPath::new(path.as_ref());
        self.workspace
            .open_file(OpenFileParams {
                project_key: self.project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");

        self.workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key: self.project_key,
                path,
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
    }

    fn is_ignored(&self, path: impl AsRef<Path>) -> bool {
        self.workspace
            .is_path_ignored(IsPathIgnoredParams {
                project_key: self.project_key,
                pgls_path: PgLSPath::new(path.as_ref()),
            })
            .unwrap()
    }
}

/// The files settings of the configuration file at or above `root`.
fn root_files(fs: &DynRef<'_, dyn FileSystem>, root: &str) -> Arc<FilesSettings> {
    let configuration = load_configuration(
        fs,
        ConfigurationPathHint::FromWorkspace(PathBuf::from(root)),
    )
    .unwrap()
    .configuration;
    Arc::new(
        FilesSettings::from_configuration(&configuration, Some(PathBuf::from(root)), None, &[])
            .unwrap(),
    )
}

/// A memory file system with a configuration file in each of the given folders.
fn file_system_with_configurations(configurations: &[(&str, &str)]) -> MemoryFileSystem {
    let mut fs = MemoryFileSystem::default();
    for (directory, configuration) in configurations {
        fs.insert(
            Path::new(directory).join(ConfigName::pgls_jsonc()),
            *configuration,
        );
    }
    fs
}

#[test]
fn files_use_the_nearest_configuration_file() {
    let fs = file_system_with_configurations(&[
        ("/repo", r#"{ "files": { "ignore": ["legacy"] } }"#),
        ("/repo/db1", r#"{ "linter": { "enabled": false } }"#),
        (
            "/repo/db2",
            r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("/repo/db2/nested", r#"{ "linter": { "enabled": false } }"#),
        // Inside a directory the root project ignores.
        ("/repo/legacy", r#"{ "linter": { "enabled": false } }"#),
        // Never looked at.
        (
            "/repo/node_modules/pkg",
            r#"{ "linter": { "enabled": false } }"#,
        ),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));

    let (project, directories) = TestProject::new(&fs, Path::new("/repo"));
    assert_eq!(
        directories,
        [
            PathBuf::from("/repo/db1"),
            PathBuf::from("/repo/db2"),
            PathBuf::from("/repo/db2/nested"),
        ]
    );

    assert_eq!(project.severities("/repo/a.sql"), [Severity::Warning]);
    assert_eq!(project.severities("/repo/db1/a.sql"), []);
    assert_eq!(project.severities("/repo/db2/sub/a.sql"), [Severity::Error]);
    assert_eq!(project.severities("/repo/db2/nested/a.sql"), []);
    assert_eq!(
        project.severities("/repo/node_modules/pkg/a.sql"),
        [Severity::Warning]
    );
    // A relative path is relative to the root of the project, like the paths of the CLI.
    assert_eq!(project.severities("db2/a.sql"), [Severity::Error]);
    // `..` leaves the folder it follows.
    assert_eq!(
        project.severities("/repo/db1/../db2/sub/a.sql"),
        [Severity::Error]
    );
    assert_eq!(project.severities("db2/nested/../a.sql"), [Severity::Error]);
    assert!(project.is_ignored("/repo/legacy/a.sql"));
}

/// The relative globs of `include` and `ignore` match from the folder of their configuration file,
/// not at any depth, for relative paths too.
#[test]
fn relative_globs_match_from_the_folder_of_their_configuration_file() {
    let fs = file_system_with_configurations(&[
        ("/repo", r#"{ "files": { "ignore": ["legacy"] } }"#),
        (
            "/repo/db",
            r#"{ "files": { "ignore": ["old/*.sql"] }, "linter": { "ignore": ["**/generated"] } }"#,
        ),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let (project, _) = TestProject::new(&fs, Path::new("/repo"));

    assert!(project.is_ignored("/repo/legacy/a.sql"));
    assert!(project.is_ignored("legacy/a.sql"));
    assert!(!project.is_ignored("/repo/app/legacy/a.sql"));

    assert!(project.is_ignored("/repo/db/old/a.sql"));
    assert!(project.is_ignored("db/old/a.sql"));
    assert!(project.is_ignored("db/x/../old/a.sql"));
    assert!(!project.is_ignored("db/x/old/a.sql"));
    assert!(!project.is_ignored("old/a.sql"));

    assert_eq!(project.severities("db/generated"), []);
    assert_eq!(project.severities("db/x/generated"), []);
    assert_eq!(project.severities("generated"), [Severity::Warning]);
}

/// Updating the root settings with `replace` resets what the configuration doesn't set, while a
/// merge keeps it, which the wasm `format` call relies on.
#[test]
fn updating_the_settings_replaces_or_merges_them() {
    let fs = file_system_with_configurations(&[(
        "/repo",
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    )]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));
    assert_eq!(project.severities("/repo/a.sql"), [Severity::Error]);

    let update = |replace: bool| {
        project
            .workspace
            .update_settings(UpdateSettingsParams {
                project_key: project.project_key,
                configuration: PartialConfiguration::default(),
                vcs_base_path: None,
                gitignore_matches: vec![],
                workspace_directory: Some(PathBuf::from("/repo")),
                replace,
            })
            .unwrap();
    };
    update(false);
    assert_eq!(project.severities("/repo/b.sql"), [Severity::Error]);
    update(true);
    assert_eq!(project.severities("/repo/c.sql"), [Severity::Warning]);
}

/// A file opened by its real path belongs to a folder that was opened through a symlink, and gets
/// its settings. `configure_project` resolves the symlink through the file system.
#[test]
fn files_below_the_real_path_of_a_symlinked_folder_use_its_settings() {
    let mut fs = MemoryFileSystem::default();
    fs.insert_symlink("/home/a/link", "/data/repo");
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));

    let workspace = WorkspaceServer::new();
    let project_key = configure_project(
        &workspace,
        &fs,
        ConfigureProjectParams {
            hint: ConfigurationPathHint::FromWorkspace(PathBuf::from("/home/a/link")),
            layers: &ConfigurationLayers::default(),
            vcs: VcsIntegration::Enabled,
        },
    )
    .unwrap()
    .project_key;
    workspace
        .update_nested_settings(UpdateNestedSettingsParams {
            project_key,
            nested: vec![crate::workspace::NestedSettingsParams {
                directory: PathBuf::from("/home/a/link/db1"),
                configuration: serde_json::from_str(
                    r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
                )
                .unwrap(),
                vcs_base_path: None,
                gitignore_matches: vec![],
            }],
        })
        .unwrap();
    let find = |path: &str| {
        workspace
            .find_project(FindProjectParams {
                path: PgLSPath::new(path),
            })
            .unwrap()
    };
    assert_eq!(find("/data/repo/db1/b.sql"), Some(project_key));
    assert_eq!(find("/data/other/../repo/c.sql"), Some(project_key));
    assert_eq!(find("/data/other/c.sql"), None);

    let project = TestProject {
        workspace: Rc::new(workspace),
        project_key,
    };
    assert_eq!(
        project.severities("/home/a/link/db1/a.sql"),
        [Severity::Error]
    );
    assert_eq!(
        project.severities("/data/repo/db1/b.sql"),
        [Severity::Error]
    );
    assert_eq!(project.severities("/data/repo/c.sql"), [Severity::Warning]);
}

/// The search doesn't descend into the folders that the root configuration ignores, except below
/// a nested configuration file: its settings decide there, so the configuration files below it
/// are still found.
#[test]
fn the_search_skips_the_folders_the_root_configuration_ignores() {
    let fs = file_system_with_configurations(&[
        (
            "/repo",
            r#"{ "files": { "ignore": ["legacy", "db1/generated"] } }"#,
        ),
        ("/repo/legacy/app", "{}"),
        ("/repo/db1", "{}"),
        (
            "/repo/db1/generated",
            r#"{ "linter": { "enabled": false } }"#,
        ),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));

    let (directories, incomplete) = project.search(
        &fs,
        NestedConfigurationSearch {
            root_files: Some(root_files(&fs, "/repo")),
            ..NestedConfigurationSearch::new("/repo")
        },
    );
    assert_eq!(
        directories,
        [
            PathBuf::from("/repo/db1"),
            PathBuf::from("/repo/db1/generated")
        ]
    );
    assert_eq!(incomplete, None);
    assert_eq!(project.severities("/repo/db1/generated/a.sql"), []);
}

/// The home directory and the filesystem roots hold unrelated projects, so their configuration
/// files are not applied, and the search says so.
#[test]
fn the_search_skips_the_home_directory() {
    let mut fs = file_system_with_configurations(&[(
        "/home/alice/project",
        r#"{ "linter": { "enabled": false } }"#,
    )]);
    fs.set_home_directory("/home/alice");
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));

    let project = TestProject::without_nested_configurations(&fs, Path::new("/home/alice"));
    let (directories, incomplete) =
        project.search(&fs, NestedConfigurationSearch::new("/home/alice"));
    assert_eq!(directories, Vec::<PathBuf>::new());
    assert_eq!(
        incomplete,
        Some(IncompleteSearch::NotAProjectFolder(PathBuf::from(
            "/home/alice"
        )))
    );
    assert_eq!(
        project.severities("/home/alice/project/a.sql"),
        [Severity::Warning]
    );

    let project = TestProject::without_nested_configurations(&fs, Path::new("/"));
    let (directories, incomplete) = project.search(&fs, NestedConfigurationSearch::new("/"));
    assert_eq!(directories, Vec::<PathBuf>::new());
    assert_eq!(
        incomplete,
        Some(IncompleteSearch::NotAProjectFolder(PathBuf::from("/")))
    );
}

/// A search for some paths, like the CLI's, only finds the configuration files on the way to
/// each path and below the paths that are folders.
#[test]
fn the_search_for_paths_only_looks_at_their_folders() {
    let mut fs = file_system_with_configurations(&[
        ("/repo", "{}"),
        ("/repo/db1", "{}"),
        ("/repo/db1/sub", "{}"),
        ("/repo/db2", "{}"),
        ("/repo/db2/nested", "{}"),
        ("/repo/db3", "{ this is not json"),
    ]);
    fs.insert(PathBuf::from("/repo/db1/sub/a.sql"), "select 1;");
    fs.insert(PathBuf::from("/repo/db2/b.sql"), "select 1;");
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));

    let (directories, incomplete) = project.search(
        &fs,
        NestedConfigurationSearch {
            paths: Some(vec![
                PathBuf::from("db1/sub/a.sql"),
                PathBuf::from("/repo/db1/sub/b.sql"),
                PathBuf::from("/repo/db2"),
                PathBuf::from("/elsewhere/c.sql"),
            ]),
            ..NestedConfigurationSearch::new("/repo")
        },
    );
    assert_eq!(
        directories,
        [
            PathBuf::from("/repo/db1"),
            PathBuf::from("/repo/db2"),
            PathBuf::from("/repo/db1/sub"),
            PathBuf::from("/repo/db2/nested"),
        ]
    );
    assert_eq!(incomplete, None);
}

/// The search stops at its depth limit and says so.
#[test]
fn the_search_reports_its_depth_limit() {
    let deep = format!(
        "/repo/{}",
        ["d"; FindFiles::DEFAULT_MAX_DEPTH + 1].join("/")
    );
    let fs =
        file_system_with_configurations(&[("/repo", "{}"), ("/repo/db1", "{}"), (&deep, "{}")]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));

    let (directories, incomplete) = project.search(&fs, NestedConfigurationSearch::new("/repo"));
    assert_eq!(directories, [PathBuf::from("/repo/db1")]);
    assert_eq!(
        incomplete,
        Some(IncompleteSearch::LimitReached(PathBuf::from("/repo")))
    );
}

/// A change of a configuration file only reloads the configuration if the search looks at its
/// folder.
#[test]
fn configuration_changes_in_skipped_folders_are_ignored() {
    let fs = file_system_with_configurations(&[
        (
            "/repo",
            r#"{ "files": { "ignore": ["legacy", "db1/generated"] } }"#,
        ),
        ("/repo/db1", "{}"),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let root_files = root_files(&fs, "/repo");
    let is_searched = |directory: &str| {
        is_searched_for_configuration(
            &fs,
            Path::new("/repo"),
            Some(&root_files),
            Path::new(directory),
        )
    };

    assert!(is_searched("/repo"));
    assert!(is_searched("/repo/db2"));
    assert!(is_searched("/repo/db1/generated"));
    assert!(!is_searched("/repo/legacy"));
    assert!(!is_searched("/repo/legacy/app"));
    assert!(!is_searched("/repo/node_modules/pkg"));
    assert!(!is_searched("/repo/.git"));
    assert!(!is_searched("/elsewhere"));
}

/// Applying the nested configuration files again replaces the ones from before, so a deleted
/// configuration file no longer applies.
#[test]
fn nested_settings_replace_the_previous_ones() {
    let mut fs = file_system_with_configurations(&[
        ("/repo", "{}"),
        ("/repo/db1", r#"{ "linter": { "enabled": false } }"#),
    ]);
    fs.remove(&Path::new("/repo/db1").join(ConfigName::pgls_jsonc()));
    let without_db1: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let with_db1: DynRef<'_, dyn FileSystem> =
        DynRef::Owned(Box::new(file_system_with_configurations(&[
            ("/repo", "{}"),
            ("/repo/db1", r#"{ "linter": { "enabled": false } }"#),
        ])));

    let (project, _) = TestProject::new(&with_db1, Path::new("/repo"));
    assert_eq!(project.severities("/repo/db1/a.sql"), []);

    assert_eq!(
        project.apply_nested_configurations(&without_db1, Path::new("/repo")),
        Vec::<PathBuf>::new()
    );
    assert_eq!(project.severities("/repo/db1/a.sql"), [Severity::Warning]);
}

/// The files below a configuration file that cannot be applied use the defaults, not the settings
/// above it, which could point at another database.
#[test]
fn a_nested_configuration_that_cannot_be_applied_uses_the_defaults() {
    let fs = file_system_with_configurations(&[
        (
            "/repo",
            r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("/repo/broken", r#"{ "files": { "ignore": ["[invalid"] } }"#),
        ("/repo/unreadable", r#"{ "linter": "#),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));

    let nested = apply_nested_configurations(
        &*project.workspace,
        &fs,
        project.project_key,
        NestedConfigurationSearch::new("/repo"),
        &ConfigurationLayers::default(),
    )
    .unwrap()
    .configurations;
    let failed: Vec<_> = nested
        .iter()
        .filter(|nested| nested.result.is_err())
        .map(|nested| nested.directory.clone())
        .collect();
    assert_eq!(
        failed,
        [
            PathBuf::from("/repo/broken"),
            PathBuf::from("/repo/unreadable")
        ]
    );

    assert_eq!(project.severities("/repo/a.sql"), [Severity::Error]);
    assert_eq!(
        project.severities("/repo/broken/a.sql"),
        [Severity::Warning]
    );
    assert_eq!(
        project.severities("/repo/unreadable/a.sql"),
        [Severity::Warning]
    );
}

/// A file belongs to the project of the deepest folder that contains it, and a project without a
/// folder contains every path.
#[test]
fn files_belong_to_the_project_of_the_deepest_folder() {
    let workspace = WorkspaceServer::new();
    let register = |path: Option<&str>| {
        workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: path.map(PathBuf::from),
                real_path: None,
            })
            .unwrap()
    };
    let find = |path: &str| {
        workspace
            .find_project(FindProjectParams {
                path: PgLSPath::new(path),
            })
            .unwrap()
    };
    let outer = register(Some("/outer"));
    let inner = register(Some("/outer/inner"));

    assert_eq!(find("/outer/a.sql"), Some(outer));
    assert_eq!(find("/outer/inner/a.sql"), Some(inner));
    assert_eq!(find("/outer/innermost/a.sql"), Some(outer));
    assert_eq!(find("/elsewhere/a.sql"), None);

    let folderless = register(None);
    assert_eq!(find("/elsewhere/a.sql"), Some(folderless));
    assert_eq!(find("/outer/inner/a.sql"), Some(inner));

    workspace
        .unregister_project_folder(UnregisterProjectFolderParams {
            path: PgLSPath::new("/outer/inner"),
        })
        .unwrap();
    assert_eq!(find("/outer/inner/a.sql"), Some(outer));
}

/// Each project has its own nested settings, even when the folder of one is below the other, as
/// with nested workspace folders. Unregistering a project removes its nested settings with it.
#[test]
fn projects_have_their_own_nested_settings() {
    let fs = file_system_with_configurations(&[
        ("/outer", "{}"),
        ("/outer/inner", r#"{ "linter": { "enabled": false } }"#),
    ]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let (outer, directories) = TestProject::new(&fs, Path::new("/outer"));
    assert_eq!(directories, [PathBuf::from("/outer/inner")]);

    let inner = outer.other(
        outer
            .workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(PathBuf::from("/outer/inner")),
                real_path: None,
            })
            .unwrap(),
    );
    inner
        .workspace
        .update_settings(UpdateSettingsParams {
            project_key: inner.project_key,
            configuration: serde_json::from_str(
                r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
            )
            .unwrap(),
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .unwrap();

    // The same file, by the project that the client says it belongs to.
    assert_eq!(outer.severities("/outer/inner/a.sql"), []);
    assert_eq!(inner.severities("/outer/inner/a.sql"), [Severity::Error]);

    outer
        .workspace
        .unregister_project_folder(UnregisterProjectFolderParams {
            path: PgLSPath::new("/outer"),
        })
        .unwrap();
    assert_eq!(inner.severities("/outer/inner/a.sql"), [Severity::Error]);
    assert!(matches!(
        outer
            .workspace
            .update_nested_settings(UpdateNestedSettingsParams {
                project_key: outer.project_key,
                nested: vec![],
            }),
        Err(WorkspaceError::NoProject(_))
    ));
}

/// Registering a folder again reuses its project instead of adding one that shadows it.
#[test]
fn registering_a_project_folder_again_reuses_its_project() {
    let workspace = WorkspaceServer::new();
    let register = |path: &str| {
        workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(PathBuf::from(path)),
                real_path: None,
            })
            .unwrap()
    };

    let first = register("/one");
    let second = register("/two");
    assert_ne!(first, second);
    assert_eq!(register("/one"), first);
}

#[test]
fn updating_the_settings_of_an_unknown_project_fails() {
    let workspace = WorkspaceServer::new();
    let result = workspace.update_settings(UpdateSettingsParams {
        project_key: ProjectKey::default(),
        configuration: PartialConfiguration::init(),
        gitignore_matches: vec![],
        vcs_base_path: None,
        workspace_directory: None,
        replace: false,
    });
    assert!(matches!(result, Err(WorkspaceError::NoProject(_))));
}

/// The user configuration only applies to the files without a project configuration at or above
/// them, as the root settings. Nested configurations never merge it implicitly, but can extend it,
/// and its directory is not a nested configuration even when it is below the root.
#[test]
fn nested_configurations_do_not_merge_the_user_configuration() {
    let home = PathBuf::from("/home/alice");
    let user_config_directory = home
        .join("Library")
        .join("Application Support")
        .join("postgres-language-server");

    let mut fs = MemoryFileSystem::default();
    fs.set_home_directory(home.clone());
    fs.set_user_config_directories(vec![user_config_directory.clone()]);
    fs.insert(
        user_config_directory.join(ConfigName::pgls_jsonc()),
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    );
    fs.insert(home.join("repo/db").join(ConfigName::pgls_jsonc()), "{}");
    fs.insert(
        home.join("repo/shared").join(ConfigName::pgls_jsonc()),
        r#"{ "extends": ["~/Library/Application Support/postgres-language-server/postgres-language-server.jsonc"] }"#,
    );
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));

    // The workspace has no project configuration.
    let root = home.join("repo");
    let loaded =
        load_configuration(&fs, ConfigurationPathHint::FromWorkspace(root.clone())).unwrap();
    assert_eq!(
        loaded.file_path(),
        Some(
            user_config_directory
                .join(ConfigName::pgls_jsonc())
                .as_path()
        )
    );

    let (project, directories) = TestProject::new(&fs, &root);
    assert_eq!(
        directories,
        [home.join("repo/db"), home.join("repo/shared")]
    );

    // No project configuration: the user configuration applies.
    assert_eq!(
        project.severities(home.join("repo/a.sql")),
        [Severity::Error]
    );
    // A nested configuration does not merge it, unless it extends it.
    assert_eq!(
        project.severities(home.join("repo/db/a.sql")),
        [Severity::Warning]
    );
    assert_eq!(
        project.severities(home.join("repo/shared/a.sql")),
        [Severity::Error]
    );
}

/// A user configuration directory below the workspace, e.g. with `XDG_CONFIG_HOME` pointing into
/// it, holds the user configuration, not a nested one.
#[test]
fn the_user_configuration_directories_are_not_nested_configurations() {
    let mut fs = file_system_with_configurations(&[
        ("/repo", "{}"),
        (
            "/repo/config/postgres-language-server",
            r#"{ "linter": { "enabled": false } }"#,
        ),
    ]);
    fs.set_user_config_directories(vec![PathBuf::from("/repo/config/postgres-language-server")]);
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));

    let (project, directories) = TestProject::new(&fs, Path::new("/repo"));
    assert_eq!(directories, Vec::<PathBuf>::new());
    assert_eq!(
        project.severities("/repo/config/postgres-language-server/a.sql"),
        [Severity::Warning]
    );
}

/// The migrations settings of a file come from its nearest configuration file: the section markers,
/// `lintDown`, and the migrations directory, which is relative to the nested configuration file.
#[test]
fn nested_configurations_have_their_own_migrations_settings() {
    const DBMATE_DROPS: &str = r#"-- migrate:up
ALTER TABLE users DROP COLUMN name;

-- migrate:down
ALTER TABLE users DROP COLUMN email;
"#;

    let mut fs = MemoryFileSystem::default();
    fs.insert(Path::new("/repo").join(ConfigName::pgls_jsonc()), "{}");
    fs.insert(
        Path::new("/repo/db").join(ConfigName::pgls_jsonc()),
        r#"{
            "migrations": {
                "migrationsDir": "migrations",
                "tool": "dbmate",
                "lintDown": false,
                "after": 20240101000000
            }
        }"#,
    );
    let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
    let (project, directories) = TestProject::new(&fs, Path::new("/repo"));
    assert_eq!(directories, [PathBuf::from("/repo/db")]);

    // The nested configuration skips the down section.
    assert_eq!(
        project.severities_of("/repo/db/migrations/20250301120000_drop.sql", DBMATE_DROPS),
        [Severity::Warning]
    );
    // The root configuration has no section markers, so both drops are checked.
    assert_eq!(
        project.severities_of("/repo/migrations/20250301120000_drop.sql", DBMATE_DROPS),
        [Severity::Warning, Severity::Warning]
    );

    // `after` applies to the migrations directory of the nested configuration only.
    assert!(project.is_ignored("/repo/db/migrations/20230101000000_old.sql"));
    assert!(!project.is_ignored("/repo/db/20230101000000_old.sql"));
    assert!(!project.is_ignored("/repo/migrations/20230101000000_old.sql"));
}

/// The migrations of a tool that runs them without psql report psql syntax. Other files, like
/// Supabase's tests, which run with psql, don't.
#[test]
fn migrations_run_without_psql_report_psql_syntax() {
    const CONTENT: &str = "-- migrate:up\n-- +goose Up\n\\set a 1\nselect :'a';\n";
    for tool in ["supabase", "dbmate", "goose", "none"] {
        let mut fs = MemoryFileSystem::default();
        fs.insert(
            Path::new("/repo").join(ConfigName::pgls_jsonc()),
            format!(r#"{{ "migrations": {{ "migrationsDir": "migrations", "tool": "{tool}" }} }}"#),
        );
        let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
        let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));
        let psql = |path: &str| {
            project
                .diagnostics_of(path, CONTENT)
                .iter()
                .filter(|diagnostic| {
                    diagnostic
                        .category()
                        .is_some_and(|category| category.name() == "migrations/psqlSyntax")
                })
                .count()
        };

        let expected = if tool == "none" { 0 } else { 2 };
        assert_eq!(
            psql("/repo/migrations/20250301120000_init.sql"),
            expected,
            "{tool}"
        );
        assert_eq!(psql("/repo/tests/init.sql"), 0, "{tool}");
    }
}

/// `after` is a number or a string, read like the versions of the migration files: the number
/// their names start with, without leading zeros. One that isn't a version ignores nothing.
#[test]
fn migrations_after_is_a_number_or_a_string() {
    let ignored = |after: &str, path: &str| {
        let mut fs = MemoryFileSystem::default();
        fs.insert(
            Path::new("/repo").join(ConfigName::pgls_jsonc()),
            format!(r#"{{ "migrations": {{ "migrationsDir": "migrations", "after": {after} }} }}"#),
        );
        let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
        TestProject::without_nested_configurations(&fs, Path::new("/repo")).is_ignored(path)
    };
    for after in ["20240101000000", r#""20240101000000""#] {
        assert!(ignored(after, "/repo/migrations/20230101000000_old.sql"));
        assert!(ignored(after, "/repo/migrations/20240101000000_same.sql"));
        assert!(!ignored(after, "/repo/migrations/20250101000000_new.sql"));
    }
    // Leading zeros don't count, in `after` and in the file names.
    for after in ["2", r#""0002""#] {
        assert!(ignored(after, "/repo/migrations/0001_a.sql"));
        assert!(ignored(after, "/repo/migrations/02_b.sql"));
        assert!(!ignored(after, "/repo/migrations/0003_c.sql"));
    }
    // A version of zeros only is 0.
    for after in ["0", r#""0000""#, "5"] {
        assert!(ignored(after, "/repo/migrations/0000_init.sql"));
    }
    assert!(!ignored("0", "/repo/migrations/0001_a.sql"));
    assert!(!ignored(r#""v1""#, "/repo/migrations/0001_a.sql"));
}

/// Without `after`, no migration is ignored, also not the first one of tools that count from 0,
/// like `0000_init.sql` of Drizzle.
#[test]
fn no_migration_is_ignored_without_after() {
    for config in [
        "{}",
        r#"{ "migrations": { "migrationsDir": "migrations" } }"#,
        r#"{ "migrations": { "migrationsDir": "migrations", "tool": "goose" } }"#,
    ] {
        let mut fs = MemoryFileSystem::default();
        fs.insert(
            Path::new("/repo").join(ConfigName::pgls_jsonc()),
            config.to_string(),
        );
        let fs: DynRef<'_, dyn FileSystem> = DynRef::Owned(Box::new(fs));
        let project = TestProject::without_nested_configurations(&fs, Path::new("/repo"));
        for path in ["0000_init.sql", "0_init.sql", "0001_next.sql"] {
            let path = format!("/repo/migrations/{path}");
            assert!(!project.is_ignored(&path), "{path} with {config}");
        }
    }
}

/// With a path, the check of the connection loads only the database of the settings that apply to
/// it, and an unreachable database of another folder isn't its error. Without one, it checks
/// every database of the project.
#[pgls_test_utils::db_test]
async fn the_connection_check_of_a_path_checks_only_its_database(test_db: PgPool) {
    use crate::features::diagnostics::CheckDatabaseConnectionParams;

    let options = test_db.connect_options();
    let database = |port: u16, database: &str| PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some(options.get_host().to_string()),
            port: Some(port),
            database: Some(database.to_string()),
            conn_timeout_secs: Some(5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let reachable = options.get_database().unwrap();
    // A port that refuses connections.
    let refused = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // A workspace with the database of the test in `db1` and `second` in `db2`.
    let workspace = |second: PartialConfiguration| {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(PathBuf::from("/repo")),
                real_path: None,
            })
            .unwrap();
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration: serde_json::from_str(r#"{ "db": { "disableConnection": true } }"#)
                    .unwrap(),
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: Some(PathBuf::from("/repo")),
                replace: true,
            })
            .unwrap();
        let nested = [
            ("db1", database(options.get_port(), reachable)),
            ("db2", second),
        ]
        .into_iter()
        .map(
            |(folder, configuration)| crate::workspace::NestedSettingsParams {
                directory: PathBuf::from("/repo").join(folder),
                configuration,
                vcs_base_path: None,
                gitignore_matches: vec![],
            },
        )
        .collect();
        workspace
            .update_nested_settings(UpdateNestedSettingsParams {
                project_key,
                nested,
            })
            .unwrap();
        (workspace, project_key)
    };
    let check = |workspace: &WorkspaceServer, project_key, path: Option<&str>| {
        workspace
            .check_database_connection(CheckDatabaseConnectionParams {
                project_key,
                path: path.map(PgLSPath::new),
                paths: None,
            })
            .unwrap()
    };
    // A connection is kept from its first load on.
    let loaded = |workspace: &WorkspaceServer| workspace.state.lock().connection_count();

    // The maintenance database is another one on the same server.
    let (both, project_key) = workspace(database(options.get_port(), "postgres"));
    // The root settings have no database.
    let root = check(&both, project_key, Some("/repo/a.sql"));
    assert!(root.errors.is_empty(), "{root:?}");
    assert_eq!(loaded(&both), 0);
    let one = check(&both, project_key, Some("/repo/db1/a.sql"));
    assert!(one.errors.is_empty(), "{one:?}");
    assert_eq!(loaded(&both), 1);
    let all = check(&both, project_key, None);
    assert!(all.errors.is_empty(), "{all:?}");
    assert_eq!(loaded(&both), 2);

    let (neighbour_down, project_key) = workspace(database(refused, reachable));
    let up = check(&neighbour_down, project_key, Some("/repo/db1/a.sql"));
    assert!(up.errors.is_empty(), "{up:?}");
    assert_eq!(up.retry_after_ms, None);
    let down = check(&neighbour_down, project_key, Some("/repo/db2/a.sql"));
    assert_eq!(down.errors.len(), 1, "{down:?}");
    let all = check(&neighbour_down, project_key, None);
    assert_eq!(all.errors.len(), 1, "{all:?}");
}

/// With several paths, the check of the connection tries each database that they use once, and
/// none that they don't use. Past the limit of paths, it tries every database of the project.
#[test]
fn the_connection_check_of_several_paths_checks_each_of_their_databases_once() {
    use crate::features::diagnostics::{CONNECTION_CHECK_PATHS_MAX, CheckDatabaseConnectionParams};

    // Ports that refuse connections. Both listeners are open at once, so the ports differ.
    let listeners = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    let [root_port, shared_port] =
        [&listeners[0], &listeners[1]].map(|listener| listener.local_addr().unwrap().port());
    drop(listeners);
    let database = |port: u16| PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            port: Some(port),
            conn_timeout_secs: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut root = PartialConfiguration::init();
    root.merge_with(database(root_port));

    let workspace = WorkspaceServer::new();
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: Some(PathBuf::from("/repo")),
            real_path: None,
        })
        .unwrap();
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: root,
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: Some(PathBuf::from("/repo")),
            replace: true,
        })
        .unwrap();
    let nested = |folder: &str, configuration| crate::workspace::NestedSettingsParams {
        directory: PathBuf::from("/repo").join(folder),
        configuration,
        vcs_base_path: None,
        gitignore_matches: vec![],
    };
    workspace
        .update_nested_settings(UpdateNestedSettingsParams {
            project_key,
            nested: vec![
                nested("one", database(shared_port)),
                nested("two", database(shared_port)),
                nested(
                    "none",
                    serde_json::from_str(r#"{ "db": { "disableConnection": true } }"#).unwrap(),
                ),
            ],
        })
        .unwrap();
    let check = |path: Option<&str>, paths: Option<Vec<PgLSPath>>| {
        workspace
            .check_database_connection(CheckDatabaseConnectionParams {
                project_key,
                path: path.map(PgLSPath::new),
                paths,
            })
            .unwrap()
            .errors
    };
    let paths = |paths: &[&str]| Some(paths.iter().map(PgLSPath::new).collect::<Vec<_>>());
    let root_address = format!("127.0.0.1:{root_port}/");
    let shared_address = format!("127.0.0.1:{shared_port}/");

    assert_eq!(check(None, paths(&[])), Vec::<String>::new());
    assert_eq!(
        check(None, paths(&["/repo/none/a.sql"])),
        Vec::<String>::new()
    );

    // One error for the database of both folders, which names only the folders that are used.
    let errors = check(None, paths(&["/repo/one/a.sql", "/repo/two/sub/a.sql"]));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&shared_address), "{errors:?}");
    assert!(
        errors[0].contains("one") && errors[0].contains("two"),
        "{errors:?}"
    );
    let errors = check(None, paths(&["/repo/one/a.sql", "/repo/one/b.sql"]));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!errors[0].contains("two"), "{errors:?}");

    let errors = check(None, paths(&["/repo/a.sql"]));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&root_address), "{errors:?}");
    // `path` and `paths` add up.
    assert_eq!(
        check(Some("/repo/a.sql"), paths(&["/repo/one/a.sql"])).len(),
        2
    );

    let many = |count: usize| {
        Some(
            (0..count)
                .map(|index| PgLSPath::new(format!("/repo/none/{index}/a.sql")))
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(check(None, many(CONNECTION_CHECK_PATHS_MAX)).len(), 0);
    assert_eq!(check(None, many(CONNECTION_CHECK_PATHS_MAX + 1)).len(), 2);
}

/// Clients and servers of versions with and without the paths of the connection check understand
/// each other.
#[test]
fn the_paths_of_the_connection_check_are_optional() {
    use crate::features::diagnostics::CheckDatabaseConnectionParams;

    /// The parameters before the path.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Old {
        project_key: ProjectKey,
    }
    let project_key = ProjectKey::default();
    let old = serde_json::to_value(Old { project_key }).unwrap();
    let read: CheckDatabaseConnectionParams = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(read.path, None);
    assert_eq!(read.paths, None);
    assert_eq!(serde_json::to_value(read).unwrap(), old);

    let new = serde_json::to_value(CheckDatabaseConnectionParams {
        project_key,
        path: Some(PgLSPath::new("/repo/a.sql")),
        paths: Some(vec![PgLSPath::new("/repo/b.sql")]),
    })
    .unwrap();
    let read: Old = serde_json::from_value(new).unwrap();
    assert_eq!(read.project_key, project_key);
}

/// When no configuration points at a database any more, its pool and snapshot are dropped, so that
/// a reload or a removed folder doesn't keep every database ever configured in memory.
#[pgls_test_utils::db_test]
async fn the_connection_of_a_removed_configuration_is_dropped(test_db: PgPool) {
    let workspace = WorkspaceServer::new();
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: Some(PathBuf::from("/repo")),
            real_path: None,
        })
        .unwrap();
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: serde_json::from_str(r#"{ "db": { "disableConnection": true } }"#)
                .unwrap(),
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: Some(PathBuf::from("/repo")),
            replace: true,
        })
        .unwrap();
    let options = test_db.connect_options();
    let nested = |databases: &[&str]| UpdateNestedSettingsParams {
        project_key,
        nested: databases
            .iter()
            .map(|database| crate::workspace::NestedSettingsParams {
                directory: PathBuf::from("/repo").join(database),
                configuration: PartialConfiguration {
                    db: Some(PartialDatabaseConfiguration {
                        host: Some(options.get_host().to_string()),
                        port: Some(options.get_port()),
                        database: Some(options.get_database().unwrap().to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vcs_base_path: None,
                gitignore_matches: vec![],
            })
            .collect(),
    };

    workspace.update_nested_settings(nested(&["db1"])).unwrap();
    let result = workspace
        .check_database_connection(
            crate::features::diagnostics::CheckDatabaseConnectionParams {
                project_key,
                path: None,
                paths: None,
            },
        )
        .unwrap();
    assert_eq!(result.errors, Vec::<String>::new());
    assert_eq!(workspace.database.pool_count(), 1);
    assert_eq!(workspace.state.lock().connection_count(), 1);
    let pools = workspace.database.cached_pools();

    // Another folder with the same database keeps it.
    workspace.update_nested_settings(nested(&["db2"])).unwrap();
    assert_eq!(workspace.database.pool_count(), 1);
    assert_eq!(workspace.state.lock().connection_count(), 1);

    workspace.update_nested_settings(nested(&[])).unwrap();
    assert_eq!(workspace.database.pool_count(), 0);
    assert_eq!(workspace.state.lock().connection_count(), 0);
    // Both pools of the database are closed, also the one for executed statements.
    for pools in pools {
        assert!(pools.pool.is_closed());
        assert!(pools.statement_pool.is_closed());
    }
}

#[pgls_test_utils::db_test]
async fn test_inlay_hints_parameter_names_setting(test_db: PgPool) {
    let path = PgLSPath::new("test.sql");
    let content = "create function point(x int, y int) returns int language sql as 'select x + y';\n\
        select point(1, 1 + 1), point(length('a'), null);\n";
    let hints = |parameter_names| {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                database: Some(
                    test_db
                        .connect_options()
                        .get_database()
                        .unwrap()
                        .to_string(),
                ),
                ..Default::default()
            }),
            inlay_hints: Some(
                pgls_configuration::inlay_hints::PartialInlayHintsConfiguration {
                    parameter_names: Some(parameter_names),
                    ..Default::default()
                },
            ),
            ..Default::default()
        });
        let (workspace, project_key) =
            get_test_workspace(Some(conf)).expect("Unable to create test workspace");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
        workspace
            .pull_inlay_hints(PullInlayHintsParams {
                generation: None,
                project_key,
                path: path.clone(),
                range: TextRange::up_to(TextSize::of(content)),
            })
            .expect("Unable to pull inlay hints")
            .hints
            .into_iter()
            .map(|hint| {
                (
                    &content[usize::from(hint.offset)..usize::from(hint.offset) + 1],
                    hint.label,
                )
            })
            .collect::<Vec<_>>()
    };
    use pgls_configuration::inlay_hints::ParameterNameHints;
    assert_eq!(hints(ParameterNameHints::All).len(), 4);
    assert_eq!(
        hints(ParameterNameHints::Literals),
        [("1", "x:".to_string()), ("n", "y:".to_string())]
    );
    assert!(hints(ParameterNameHints::None).is_empty());
}

/// Statements in `BEGIN ATOMIC` and `RETURN` bodies, and in `'...'` and `E'...'` bodies with
/// escapes, get tokens, hover, and diagnostics at the right place in the file.
#[pgls_test_utils::db_test]
async fn test_sql_function_bodies(test_db: PgPool) {
    test_db
        .execute("create table body_users (id int, name text);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    let path = PgLSPath::new("test.sql");
    let content = "create function atomic_fn(p int) returns int language sql\n\
        begin atomic select p + id from body_users; end;\n\
        create function return_fn(p int) returns int return p + 1;\n\
        create function quoted_fn(p text) returns text language sql\n\
        as 'select name || ''x'' || p from body_users where name = ''y'' and nope = 1';\n\
        create function escaped_fn() returns text language sql\n\
        as E'select \\'\\u00e9\\' || name from body_users where gone = 1';\n\
        create function unicode_fn() returns text language sql\n\
        as U&'select ''\\00e9'' || name from body_users where missing = 1';\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let tokens = workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens
        .into_iter()
        .map(|token| (&content[token.range], token.kind))
        .collect::<Vec<_>>();
    assert_eq!(
        tokens,
        vec![
            ("int", SemanticTokenKind::Type),
            ("int", SemanticTokenKind::Type),
            ("p", SemanticTokenKind::Parameter),
            ("id", SemanticTokenKind::Property),
            ("body_users", SemanticTokenKind::Class),
            ("int", SemanticTokenKind::Type),
            ("int", SemanticTokenKind::Type),
            ("p", SemanticTokenKind::Parameter),
            ("text", SemanticTokenKind::Type),
            ("text", SemanticTokenKind::Type),
            ("name", SemanticTokenKind::Property),
            ("p", SemanticTokenKind::Parameter),
            ("body_users", SemanticTokenKind::Class),
            ("name", SemanticTokenKind::Property),
            ("text", SemanticTokenKind::Type),
            ("name", SemanticTokenKind::Property),
            ("body_users", SemanticTokenKind::Class),
            ("text", SemanticTokenKind::Type),
            ("name", SemanticTokenKind::Property),
            ("body_users", SemanticTokenKind::Class),
        ]
    );

    let hover = |needle: &str| {
        let offset = content.find(needle).expect("needle in content") + 1;
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
    };
    let blocks = hover("id from body_users; end");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.body_users.id"), "{blocks:?}");
    let blocks = hover("name = ''y''");
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert!(blocks[0].contains("public.body_users.name"), "{blocks:?}");

    let diagnostics = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull diagnostics")
        .diagnostics;
    let unknown_columns = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .category()
                .is_some_and(|category| category.name() == "lint/unknownColumn")
        })
        .map(|diagnostic| &content[diagnostic.location().span.expect("a span")])
        .collect::<Vec<_>>();
    assert_eq!(
        unknown_columns,
        ["nope", "gone", "missing"],
        "{diagnostics:#?}"
    );
}

const GOOSE_ENVSUB: &str = "-- +goose Up\n-- +goose ENVSUB ON\ncreate table ${SCHEMA}.events (id bigint, at timestamp);\ndrop table ${SCHEMA:-public}.old_events;\n-- +goose ENVSUB OFF\nselect ${NOT_SUBSTITUTED};\n";

#[test]
fn test_goose_envsub_expansions_are_analysed_as_parameters() {
    let categories = migration_diagnostics(MigrationTool::Goose, None, GOOSE_ENVSUB);
    // Only the expansion after `ENVSUB OFF` is a syntax error, and the rules still run.
    assert_eq!(
        categories
            .iter()
            .filter(|category| *category == "syntax")
            .count(),
        1,
        "{categories:?}"
    );
    assert!(
        categories
            .iter()
            .any(|category| category == "lint/banDropTable"),
        "{categories:?}"
    );
}

#[test]
fn test_goose_envsub_needs_the_goose_tool() {
    // Other tools don't replace the expansions, so they stay syntax errors.
    for tool in [MigrationTool::Plain, MigrationTool::Dbmate] {
        let categories = migration_diagnostics(tool, None, GOOSE_ENVSUB);
        assert_eq!(
            categories
                .iter()
                .filter(|category| *category == "syntax")
                .count(),
            3,
            "{tool:?}: {categories:?}"
        );
    }
}

#[test]
fn test_goose_envsub_follows_settings_changes() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("20250301120000_migration.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: GOOSE_ENVSUB.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let syntax_errors = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .iter()
            .filter(|d| d.category().is_some_and(|c| c.name() == "syntax"))
            .count()
    };

    assert_eq!(syntax_errors(), 3);
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: PartialConfiguration {
                migrations: Some(PartialMigrationsConfiguration {
                    tool: Some(MigrationTool::Goose),
                    ..Default::default()
                }),
                ..Default::default()
            },
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .expect("Unable to update the settings");
    // Only the expansion after `ENVSUB OFF` is left.
    assert_eq!(syntax_errors(), 1);
}

#[test]
fn test_goose_envsub_expansions_stay_as_written() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(
            r#"{"linter": {"rules": {"all": true}}, "format": {"enabled": true}, "migrations": {"tool": "goose"}}"#,
        )
        .unwrap(),
    );
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let content = "-- +goose Up\n-- +goose ENVSUB ON\ncreate table ${SCHEMA}.events (id bigint, at timestamp);\ncreate table logs (at timestamp);\n";
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");

    let fixed = workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key,
            path: path.clone(),
            fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored")
        .code;
    // The statement with the expansion is fixed around it, and the expansion stays as written.
    assert_eq!(
        fixed.to_lowercase(),
        "-- +goose up\n-- +goose envsub on\ncreate table if not exists ${schema}.events (id bigint, at timestamptz);\ncreate table if not exists logs (at timestamptz);\n"
    );

    // The formatter formats the statement around the expansion, which stays as written.
    let formatted = workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path: path.clone(),
            range: None,
        })
        .expect("Unable to format file");
    assert_eq!(
        formatted.formatted,
        "-- +goose Up\n-- +goose ENVSUB ON\ncreate table ${SCHEMA}.events (\n  id bigint,\n  at timestamp\n);\ncreate table logs (at timestamp);\n"
    );
    assert!(
        formatted.diagnostics.is_empty(),
        "{:?}",
        formatted.diagnostics
    );
}

#[test]
fn test_no_fix_inside_a_goose_envsub_expansion() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(
            r#"{"linter": {"rules": {"all": true}}, "migrations": {"tool": "goose"}}"#,
        )
        .unwrap(),
    );
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    // `NOT VALID` goes after the last token of the constraint, the whole `${PARENT}`, and not
    // inside it.
    let content = "-- +goose Up\n-- +goose ENVSUB ON\nalter table orders add constraint orders_parent_fk foreign key (parent_id) references ${PARENT};\n";
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .expect("Unable to open test file");
    let fixed = workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key,
            path,
            fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
            only: vec!["constraintMissingNotValid".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored")
        .code;
    assert_eq!(
        fixed,
        "-- +goose Up\n-- +goose ENVSUB ON\nalter table orders add constraint orders_parent_fk foreign key (parent_id) references ${PARENT} not valid;\n"
    );
}

/// The diagnostics of a goose migration with `ENVSUB` on for `sql`.
fn goose_envsub_diagnostics(sql: &str) -> Vec<String> {
    migration_diagnostics(
        MigrationTool::Goose,
        None,
        &format!("-- +goose Up\n-- +goose ENVSUB ON\n{sql}\n"),
    )
}

#[test]
fn test_goose_envsub_more_than_nine_expansions() {
    let categories = goose_envsub_diagnostics(
        "select ${A}, ${B}, ${C}, ${D}, ${E}, ${F}, ${G}, ${H}, ${I}, ${J};",
    );
    assert_eq!(categories, Vec::<String>::new());
}

#[test]
fn named_parameter_in_a_join_condition_is_a_value() {
    // A value: the relations are still checked.
    let categories = migration_diagnostics(
        MigrationTool::Plain,
        None,
        "select * from orders join customers on :enabled;",
    );
    assert_eq!(
        categories,
        ["lint/unknownRelation", "lint/unknownRelation"],
        "{categories:?}"
    );
}

#[test]
fn test_goose_envsub_expansion_in_a_default_keeps_the_table() {
    // The table is still created for the statements after it.
    let categories = goose_envsub_diagnostics(
        "create table events (id int default '${ID}');\nselect missing from events;",
    );
    assert_eq!(categories, ["lint/unknownColumn"]);
}

/// A file of a workspace with the configuration of `init`.
struct TemplateFile {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    path: PgLSPath,
}

impl TemplateFile {
    /// Opens `content` at `path` in a workspace with `configuration` on top of `init`.
    fn open(configuration: &str, path: &str, content: &str) -> Self {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(serde_json::from_str::<PartialConfiguration>(configuration).unwrap());
        let (workspace, project_key) =
            get_test_workspace(Some(conf)).expect("Unable to create test workspace");
        let file = Self {
            workspace,
            project_key,
            path: PgLSPath::new(path),
        };
        file.workspace
            .open_file(OpenFileParams {
                project_key,
                path: file.path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
        file
    }

    /// The category of each diagnostic, with the text it points at, sorted.
    fn diagnostics(&self) -> Vec<(String, String)> {
        let content = self
            .workspace
            .get_file_content(crate::workspace::GetFileContentParams {
                generation: None,
                project_key: self.project_key,
                path: self.path.clone(),
            })
            .expect("Unable to get the file content");
        let mut diagnostics = self
            .workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key: self.project_key,
                path: self.path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.category().map_or("", |c| c.name()).to_string(),
                    diagnostic
                        .location()
                        .span
                        .map_or("", |span| &content[span])
                        .to_string(),
                )
            })
            .collect::<Vec<_>>();
        diagnostics.sort();
        diagnostics
    }

    /// The formatted file, and the descriptions of the diagnostics of the formatter.
    fn formatted(&self) -> (String, Vec<String>) {
        let result = self
            .workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key: self.project_key,
                path: self.path.clone(),
                range: None,
            })
            .expect("Unable to format file");
        (
            result.formatted,
            result
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.description_text().to_string())
                .collect(),
        )
    }

    /// The categories of the diagnostics, sorted.
    fn categories(&self) -> Vec<String> {
        self.diagnostics()
            .into_iter()
            .map(|(category, _)| category)
            .collect()
    }
}

#[test]
fn go_printf_templates_are_analysed_around_their_directives() {
    let content = "create table events (id bigint, payload json);\nselect * from %s.%s where id = %d and note = '%s' and id %% 2 = 0;\nselect missing from events where id = %d;\nselect 'abc'::int + %d;\nselect %d frm t;\n";
    let file = TemplateFile::open(
        r#"{ "templating": { "syntax": "go-printf" }, "linter": { "rules": { "preferJsonb": "warn" } } }"#,
        "queries.sql",
        content,
    );
    // The statements with a value placeholder are still checked against the catalog.
    assert_eq!(
        file.diagnostics(),
        [
            (
                "lint/preferJsonb".to_string(),
                "create table events (id bigint, payload json);".to_string()
            ),
            ("lint/unknownColumn".to_string(), "missing".to_string()),
            ("syntax".to_string(), "select %d frm t;".to_string()),
        ]
    );
    // Without the setting, the directives are syntax errors.
    let file = TemplateFile::open("{}", "queries.sql", content);
    assert_eq!(
        file.categories()
            .iter()
            .filter(|category| *category == "syntax")
            .count(),
        4,
    );
}

#[test]
fn rust_fmt_templates_are_analysed_around_their_directives() {
    let file = TemplateFile::open(
        r#"{ "templating": { "syntax": "rust-fmt" }, "linter": { "rules": { "preferJsonb": "warn" } } }"#,
        "queries.sql",
        "create table {schema}.events (id bigint, payload json);\nselect * from {schema}.{table} where id = {} and tags = '{{a,b}}' and n = {0:>4};\n",
    );
    assert_eq!(file.categories(), ["lint/preferJsonb"]);
}

#[test]
fn template_directives_are_not_fixed_but_formatted_around() {
    let file = TemplateFile::open(
        r#"{ "templating": { "syntax": "go-printf" }, "format": { "enabled": true } }"#,
        "queries.sql",
        "update users set name = 'a', name = 'b';\nupdate users set name = %s, name = %s;\nselect   %s   from   t;\nselect   1;\n",
    );
    // The fix of the second statement would remove a directive.
    let fixed = file
        .workspace
        .fix_file(FixFileParams {
            generation: None,
            project_key: file.project_key,
            path: file.path.clone(),
            fix_file_mode: FixFileMode::SafeAndUnsafeFixes,
            only: vec!["banDuplicateColumnAssignments".parse().unwrap()],
            skip: vec![],
        })
        .expect("Unable to fix file")
        .expect("the file is not ignored")
        .code;
    assert_eq!(
        fixed,
        "update users set name = 'b';\nupdate users set name = %s, name = %s;\nselect   %s   from   t;\nselect   1;\n"
    );
    // The formatter formats around the directives.
    let (formatted, diagnostics) = file.formatted();
    assert_eq!(
        formatted,
        "update users set name = 'a', name = 'b';\nupdate users set name = %s, name = %s;\nselect %s from t;\nselect 1;\n"
    );
    assert_eq!(diagnostics, Vec::<String>::new());
}

#[test]
fn templates_and_envsub_are_formatted_around_their_placeholders() {
    let format = |configuration: &str, content: &str| {
        let file = TemplateFile::open(configuration, "queries.sql", content);
        let (formatted, diagnostics) = file.formatted();
        // Formatting the output again changes nothing.
        let again = TemplateFile::open(configuration, "queries.sql", &formatted).formatted();
        assert_eq!(
            again,
            (formatted.clone(), diagnostics.clone()),
            "{formatted}"
        );
        (formatted, diagnostics)
    };
    let go = r#"{ "templating": { "syntax": "go-printf" }, "format": { "enabled": true } }"#;
    assert_eq!(
        format(
            go,
            "select   *   from %s.users   where id = %d and note = '%s'   and n %% 2 = 0;\nselect a, /* %v */ b   from app_%s;\n"
        ),
        (
            "select * from %s.users where id = %d and note = '%s' and n %% 2 = 0;\nselect a, /* %v */ b from app_%s;\n".to_string(),
            vec![]
        )
    );
    // A `%` that is no directive, which Go would mangle, is kept as written.
    assert_eq!(
        format(go, "select 7 %% 2,  8 % 3, %d;\n"),
        (
            "select 7 %% 2,  8 % 3, %d;\n".to_string(),
            vec!["Format error: Placeholders could not be restored after formatting, the statement was left untouched".to_string()]
        )
    );
    assert_eq!(
        format(
            r#"{ "templating": { "syntax": "rust-fmt" }, "format": { "enabled": true } }"#,
            "select {}  ,  {name}   from {schema}.t where tags = '{{a}}' and n = {0:>4};\n"
        ),
        (
            "select {}, {name} from {schema}.t where tags = '{{a}}' and n = {0:>4};\n".to_string(),
            vec![]
        )
    );
    assert_eq!(
        format(
            r#"{ "migrations": { "tool": "goose" }, "format": { "enabled": true } }"#,
            "-- +goose Up\n-- +goose ENVSUB ON\ninsert into   ${SCHEMA}.audit_log (message) values ('${MESSAGE}');\n"
        ),
        (
            "-- +goose Up\n-- +goose ENVSUB ON\ninsert into ${SCHEMA}.audit_log (message) values ('${MESSAGE}');\n".to_string(),
            vec![]
        )
    );
}

#[test]
fn templates_are_formatted_at_every_line_width() {
    let content = "select id, name, email, created_at, updated_at from %s.users where tenant_id = %d and status = %s;\n";
    for width in [80, 100] {
        let file = TemplateFile::open(
            &format!(
                r#"{{ "templating": {{ "syntax": "go-printf" }}, "format": {{ "enabled": true, "lineWidth": {width} }} }}"#
            ),
            "queries.sql",
            content,
        );
        let (formatted, diagnostics) = file.formatted();
        assert_eq!(diagnostics, Vec::<String>::new(), "{width}");
        assert!(
            formatted.lines().all(|line| line.len() <= width),
            "{width}: {formatted}"
        );
        assert_eq!(
            formatted.split_whitespace().collect::<Vec<_>>(),
            content.split_whitespace().collect::<Vec<_>>(),
            "{width}"
        );
    }
}

#[test]
fn ambiguous_template_placeholders_are_reported_on_the_directive() {
    let file = TemplateFile::open(
        r#"{ "templating": { "syntax": "go-printf" } }"#,
        "queries.sql",
        "select a %s from t;\nselect a as %s from t where id = %d;\n",
    );
    assert_eq!(
        file.diagnostics(),
        [("syntax".to_string(), "%s".to_string())]
    );
    let message = file
        .workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key: file.project_key,
            path: file.path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .unwrap()
        .diagnostics[0]
        .description_text()
        .to_string();
    assert_eq!(
        message,
        "A template placeholder directly after `a` can't be read: write `AS` before an alias; a placeholder can stand for a name or a value, not a SQL clause."
    );
}

/// libpg_query reads a parameter after a type name as a typed literal, which Postgres rejects. A
/// placeholder there is what the host writes: Go writes the column `at` with the alias `a0` for
/// `at %s`, and psql the typed literal `timestamp '2026-01-01'` for `timestamp :x` with that
/// value. So the statement isn't typechecked, like one with psql's `:'x'`.
#[test]
fn a_placeholder_after_a_type_name_is_not_a_typed_literal() {
    let check = |configuration: &str, sql: &str| {
        TemplateFile::open(configuration, "queries.sql", sql).categories()
    };
    let go = r#"{ "templating": { "syntax": "go-printf" } }"#;
    assert_eq!(
        check(go, "select at %s;\nselect timestamp %s;\n"),
        Vec::<String>::new()
    );
    assert_eq!(
        check("{}", "select at :x;\nselect a :x;\nselect timestamp :x;\n"),
        Vec::<String>::new()
    );
}

#[test]
fn templating_follows_settings_changes() {
    let file = TemplateFile::open("{}", "queries.sql", "select * from %s.%s where id = %d;\n");
    assert_eq!(file.categories(), ["syntax"]);
    file.workspace
        .update_settings(UpdateSettingsParams {
            project_key: file.project_key,
            configuration: serde_json::from_str(r#"{ "templating": { "syntax": "go-printf" } }"#)
                .unwrap(),
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .expect("Unable to update the settings");
    assert_eq!(file.categories(), Vec::<String>::new());
}

#[test]
fn templating_include_selects_the_template_files() {
    let configuration = r#"{ "templating": { "syntax": "go-printf", "include": ["queries/**"] } }"#;
    let content = "select * from %s where id = %d;\n";
    assert_eq!(
        TemplateFile::open(configuration, "queries/users.sql", content).categories(),
        Vec::<String>::new()
    );
    assert_eq!(
        TemplateFile::open(configuration, "migrations/users.sql", content).categories(),
        ["syntax"]
    );
}

/// Lint, hover and completions see the same catalog at each statement: after a down section,
/// after a statement that doesn't parse, and after a statement on identifier parameters.
#[sqlx::test(migrator = "pgls_test_utils::MIGRATIONS")]
async fn lint_hover_and_completions_see_the_same_catalog(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Dbmate),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("20250301120000_migration.sql");

    // Opens `content` without the `|`, and returns the typecheck diagnostics of the file, the
    // completions at the `|`, and the hover on each needle.
    let check = |content: &str, needles: &[&str]| {
        let cursor = content.find('|').expect("cursor in content");
        let content = content.replace('|', "");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.clone(),
                version: 1,
            })
            .expect("Unable to open test file");
        let typecheck: Vec<_> = workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .into_iter()
            .filter(is_typecheck)
            .map(|diagnostic| {
                let span = diagnostic.location().span.expect("span");
                content[span].to_string()
            })
            .collect();
        let completions: Vec<_> = workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(cursor).unwrap().into(),
            })
            .expect("Unable to request completions")
            .items
            .into_iter()
            .map(|item| item.label)
            .collect();
        let hovers: Vec<_> = needles
            .iter()
            .map(|needle| {
                let offset = content.rfind(needle).expect("needle in content") + 2;
                workspace
                    .on_hover(OnHoverParams {
                        generation: None,
                        project_key,
                        path: path.clone(),
                        position: u32::try_from(offset).unwrap().into(),
                    })
                    .expect("Unable to hover")
                    .markdown_blocks
                    .join("\n")
            })
            .collect();
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: path.clone(),
            })
            .expect("Unable to close test file");
        (typecheck, completions, hovers)
    };

    // The changes of a down section don't carry into the next up section, also for its first
    // statement.
    let (typecheck, completions, hovers) = check(
        "-- migrate:up\n\
         create table walk_items (id int);\n\
         -- migrate:down\n\
         alter table walk_items add column down_only int;\n\
         -- migrate:up\n\
         select | from walk_items;\n\
         select down_only from walk_items;\n",
        &["walk_items;"],
    );
    assert_eq!(typecheck, ["down_only"]);
    assert!(completions.contains(&"id".to_string()), "{completions:?}");
    assert!(
        !completions.contains(&"down_only".to_string()),
        "{completions:?}"
    );
    assert!(hovers[0].contains("- id: int4"), "{hovers:?}");
    assert!(!hovers[0].contains("down_only"), "{hovers:?}");

    // A statement that doesn't parse may have created anything, but the objects created before
    // it are still known.
    let (typecheck, completions, hovers) = check(
        "create table walk_parsed (id int);\n\
         create tabel walk_unparsed (id int);\n\
         select id from walk_unparsed;\n\
         select | from walk_parsed;\n",
        &["walk_parsed;"],
    );
    assert!(typecheck.is_empty(), "{typecheck:?}");
    assert!(completions.contains(&"id".to_string()), "{completions:?}");
    assert!(hovers[0].contains("- id: int4"), "{hovers:?}");

    // The names of a statement with identifier parameters are placeholders: `:tbl` doesn't
    // create a table `tbl`.
    let (typecheck, completions, hovers) = check(
        "create table :tbl (id int);\n\
         select id from tbl;\n\
         select | from tbl;\n",
        &["tbl;"],
    );
    assert!(typecheck.is_empty(), "{typecheck:?}");
    assert!(!completions.contains(&"id".to_string()), "{completions:?}");
    assert_eq!(hovers, [""]);
}

/// Hover and completions resume the walk over the statements from a checkpoint before the
/// statement, as long as the text before the checkpoint doesn't change.
#[pgls_test_utils::db_test]
async fn walks_resume_from_checkpoints_before_the_edit(test_db: PgPool) {
    use std::sync::atomic::Ordering;

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Dbmate),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("20250301120000_migration.sql");

    let tables: String = (0..200)
        .map(|i| format!("create table checkpoint_t{i} (id int);\n"))
        .collect();
    let file = |early_columns: &str, before_last: &str, last: &str| {
        format!("create table checkpoint_early ({early_columns});\n{tables}{before_last}{last}\n")
    };
    let version = std::cell::Cell::new(1);
    let change = |content: &str| {
        version.set(version.get() + 1);
        workspace
            .change_file(crate::workspace::ChangeFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: version.get(),
            })
            .expect("Unable to change test file");
    };
    // The statements that the request walked, and its result.
    let walked = |request: &dyn Fn() -> Vec<String>| {
        let before = workspace.walked_statements.load(Ordering::Relaxed);
        let result = request();
        (
            workspace.walked_statements.load(Ordering::Relaxed) - before,
            result,
        )
    };
    let hover = |content: &str, needle: &str| {
        let offset = content.rfind(needle).expect("needle in content") + 2;
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
    };
    let complete = |content: &str, needle: &str| {
        let offset = content.rfind(needle).expect("needle in content") + needle.len();
        workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to request completions")
            .items
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };

    let content = file("id int", "", "select id from checkpoint_early;");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let (count, blocks) = walked(&|| hover(&content, "checkpoint_early;"));
    assert!(count > 200, "{count}");
    assert!(blocks[0].contains("- id: int4"), "{blocks:?}");
    // A repeated request finds the references and the snapshot in the cache.
    let (count, blocks) = walked(&|| hover(&content, "checkpoint_early;"));
    assert_eq!(count, 0);
    assert!(blocks[0].contains("- id: int4"), "{blocks:?}");

    // An edit in the hovered statement keeps the checkpoint before it.
    let content = file("id int", "", "select id  from checkpoint_early;");
    change(&content);
    let (count, blocks) = walked(&|| hover(&content, "checkpoint_early;"));
    assert_eq!(count, 1);
    assert!(blocks[0].contains("- id: int4"), "{blocks:?}");

    // So does a new statement after it. Completions walk to the start of their statement.
    let content = file(
        "id int",
        "select id from checkpoint_early;\n",
        "select  from checkpoint_early;",
    );
    change(&content);
    let (count, labels) = walked(&|| complete(&content, "select "));
    assert_eq!(count, 1);
    assert!(labels.contains(&"id".to_string()), "{labels:?}");

    // An edit before the checkpoints drops them: the statements after it see the new column.
    let content = file(
        "id int, extra int",
        "select id from checkpoint_early;\n",
        "select  from checkpoint_early;",
    );
    change(&content);
    let (count, labels) = walked(&|| complete(&content, "select "));
    assert!(count > 200, "{count}");
    assert!(labels.contains(&"extra".to_string()), "{labels:?}");
    // Hover on the same statement resumes from the checkpoint that completions recorded.
    let (count, blocks) = walked(&|| hover(&content, "checkpoint_early;"));
    assert_eq!(count, 1);
    assert!(blocks[0].contains("- extra: int4"), "{blocks:?}");

    // The walk also records a checkpoint at the statement where the last change starts, so the
    // next keystroke there walks from it.
    let content = file(
        "id int, extra int",
        "select id from checkpoint_t1;\n",
        "select  from checkpoint_early;",
    );
    change(&content);
    let (count, _) = walked(&|| hover(&content, "checkpoint_early;"));
    assert!(count > 200, "{count}");
    let content = file(
        "id int, extra int",
        "select id from checkpoint_t12;\n",
        "select  from checkpoint_early;",
    );
    change(&content);
    let (count, blocks) = walked(&|| hover(&content, "checkpoint_early;"));
    assert_eq!(count, 2);
    assert!(blocks[0].contains("- extra: int4"), "{blocks:?}");

    // A section marker right before the statement of a checkpoint puts it in another section,
    // so the checkpoint doesn't fit anymore. The walk resumes from the one before.
    let marked = content.replace(
        "select  from checkpoint_early;",
        "-- migrate:down\nselect  from checkpoint_early;",
    );
    change(&marked);
    let (count, _) = walked(&|| hover(&marked, "checkpoint_early;"));
    assert_eq!(count, 2);

    assert!(
        workspace
            .document_cache_stats(&path)
            .unwrap()
            .walk_checkpoints
            <= 4
    );
}

/// A walk that resumes from a checkpoint sees the whole file, like a walk from the start: hover
/// in a trigger function after an edit in it knows `NEW` from the trigger created before the
/// checkpoint, and from a trigger after the function, also after an edit of the trigger.
#[pgls_test_utils::db_test]
async fn resumed_walks_see_the_whole_file(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let file = |value: &str| {
        format!(
            "create table resumed_items (id int, price int);
create function resumed_touch() returns trigger language plpgsql as $$ begin return new; end $$;
create trigger resumed_touch before update on resumed_items
  for each row execute function resumed_touch();
create or replace function resumed_touch() returns trigger language plpgsql as $$
begin
  new.price := {value};
  return new;
end $$;
"
        )
    };
    let hover = |content: &str| {
        let offset = content.find("price :=").expect("needle in content");
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
    };

    let content = file("1");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let blocks = hover(&content);
    assert!(
        blocks
            .iter()
            .any(|block| block.contains("`public.resumed_items.price`")),
        "{blocks:?}"
    );

    // The walk resumes from the checkpoint at the function, after the trigger.
    let content = file("2");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 2,
        })
        .expect("Unable to change test file");
    let blocks = hover(&content);
    assert!(
        blocks
            .iter()
            .any(|block| block.contains("`public.resumed_items.price`")),
        "{blocks:?}"
    );

    // A trigger function also sees the triggers after it. What it resolved depends on them, so
    // an edit of one after it takes it out of the cache.
    let later = |table: &str| {
        format!(
            "create table resumed_items (id int, price int);
create table resumed_others (id int, price text);
create function resumed_later() returns trigger language plpgsql as $$
begin
  new.price := 1;
  return new;
end $$;
create trigger resumed_later before update on {table}
  for each row execute function resumed_later();
"
        )
    };
    let content = later("resumed_items");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 3,
        })
        .expect("Unable to change test file");
    let blocks = hover(&content);
    assert!(
        blocks
            .iter()
            .any(|block| block.contains("`public.resumed_items.price`")),
        "{blocks:?}"
    );
    let content = later("resumed_others");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 4,
        })
        .expect("Unable to change test file");
    let blocks = hover(&content);
    assert!(
        blocks
            .iter()
            .any(|block| block.contains("`public.resumed_others.price`")),
        "{blocks:?}"
    );
}

/// A statement that looks at the statements after it, like a trigger function at its triggers,
/// keeps the checkpoints and the snapshot after it: an edit at the end of the file walks from
/// there, and only what the trigger function resolved is resolved again.
#[pgls_test_utils::db_test]
async fn walks_after_a_trigger_function_resume_at_the_edit(test_db: PgPool) {
    use std::sync::atomic::Ordering;

    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let path = PgLSPath::new("test.sql");
    let tables: String = (0..100)
        .map(|i| format!("create table ahead_t{i} (id int, price int);\n"))
        .collect();
    let file = |trigger_table: &str, value: &str| {
        format!(
            "create function ahead() returns trigger language plpgsql as $$ begin new.price := 1; return new; end $$;
{tables}create trigger ahead before update on {trigger_table} for each row execute function ahead();
select price from ahead_t7 where id = {value};
"
        )
    };
    let version = std::cell::Cell::new(1);
    let change = |content: &str| {
        version.set(version.get() + 1);
        workspace
            .change_file(crate::workspace::ChangeFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: version.get(),
            })
            .expect("Unable to change test file");
    };
    // The statements that hover on the first `needle` walked, and its result.
    let hover = |content: &str, needle: &str| {
        let before = workspace.walked_statements.load(Ordering::Relaxed);
        let offset = content.find(needle).expect("needle in content");
        let blocks = workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks;
        let walked = workspace.walked_statements.load(Ordering::Relaxed) - before;
        (walked, blocks.join("\n"))
    };

    let content = file("ahead_t1", "1");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let (_, blocks) = hover(&content, "price := 1");
    assert!(blocks.contains("ahead_t1.price`"), "{blocks}");
    let (walked, _) = hover(&content, "price from");
    assert!(walked > 100, "{walked}");

    // The statement of the edit.
    let content = file("ahead_t1", "12");
    change(&content);
    let (walked, blocks) = hover(&content, "price from");
    assert_eq!(walked, 1);
    assert!(blocks.contains("ahead_t7.price`"), "{blocks}");

    // The trigger function is resolved again with the table that its trigger is on now.
    let content = file("ahead_t2", "12");
    change(&content);
    let (walked, blocks) = hover(&content, "price := 1");
    assert!(walked < 10, "{walked}");
    assert!(blocks.contains("ahead_t2.price`"), "{blocks}");
}

/// The analysis and the editor walks of a content share what they take of its statements: it
/// is built once per edit, by whichever request comes first.
#[pgls_test_utils::db_test]
async fn diagnostics_and_hover_share_the_walk_input(test_db: PgPool) {
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);
    let path = PgLSPath::new("test.sql");
    let file = |value: &str| {
        format!(
            "create table shared_items (id int, price int);
update shared_items set price = {value} where id = 1;
"
        )
    };
    let builds = || {
        workspace
            .document(&path)
            .expect("the document is open")
            .cache()
            .walk_input_builds()
    };
    let diagnostics = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics");
    };
    let hover = |content: &str| {
        let offset = content.rfind("price =").expect("needle in content");
        let blocks = workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks;
        assert!(
            blocks
                .iter()
                .any(|block| block.contains("`public.shared_items.price`")),
            "{blocks:?}"
        );
    };

    let content = file("1");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    diagnostics();
    hover(&content);
    assert_eq!(builds(), 1, "hover takes the input of the diagnostics");

    let content = file("2");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 2,
        })
        .expect("Unable to change test file");
    hover(&content);
    diagnostics();
    assert_eq!(builds(), 2, "the diagnostics take the input of hover");
}

/// After an edit, the analysis resumes at the statement of the edit and keeps the diagnostics
/// of the statements before it, unless one of them looks at the statements after it, like a
/// `BEGIN` that is never committed. The diagnostics are those of a document opened on the text.
#[test]
fn analyses_after_an_edit_resume_at_its_statement() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("resume.sql");
    let summary = |diagnostics: Vec<pgls_diagnostics::serde::Diagnostic>| -> Vec<String> {
        diagnostics
            .iter()
            // The same for both documents, whose paths differ.
            .map(|diagnostic| format!("{diagnostic:?}").replace("resume.sql", "test.sql"))
            .collect()
    };
    let pull = |path: &PgLSPath| {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 1000,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
    };
    // The diagnostics of a document opened on `content`.
    let fresh = |content: &str| {
        let path = PgLSPath::new("test.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
        let diagnostics = pull(&path);
        workspace
            .close_file(crate::workspace::CloseFileParams { project_key, path })
            .expect("Unable to close test file");
        diagnostics
    };
    let version = std::cell::Cell::new(1);
    // How many statements the analysis after changing the content to `content` visited, and
    // its diagnostics.
    let analysed = |content: &str| {
        version.set(version.get() + 1);
        workspace
            .change_file(crate::workspace::ChangeFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: version.get(),
            })
            .expect("Unable to change the file");
        let before = workspace
            .analysed_statements
            .load(std::sync::atomic::Ordering::Relaxed);
        let diagnostics = pull(&path);
        let count = workspace
            .analysed_statements
            .load(std::sync::atomic::Ordering::Relaxed)
            - before;
        let diagnostics = summary(diagnostics);
        assert_eq!(diagnostics, summary(fresh(content)), "{content}");
        (count, diagnostics)
    };

    let tables: String = (0..100)
        .map(|i| format!("create table t{i} (id int);\nalter table t{i} drop column id;\n"))
        .collect();
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: tables.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    // The first edit analyses the whole file, and keeps where it is for the next one.
    let typed = tables.replace(
        "create table t90 (id int)",
        "create table t90 (id int, a int)",
    );
    let (count, diagnostics) = analysed(&typed);
    assert_eq!(count, 200);
    assert_eq!(diagnostics.len(), 100, "{diagnostics:?}");
    let typed = typed.replace("a int", "ab int");
    assert_eq!(analysed(&typed).0, 20);
    // An edit after the statement of the last one resumes there too.
    let typed = typed.replace(
        "drop column id;\ncreate table t95",
        "drop column id;\ncreate table t95_",
    );
    assert_eq!(analysed(&typed).0, 20);

    // A transaction that the file doesn't commit is reported on its `BEGIN`, which looks at the
    // statements after it. The analysis resumes before it, once an analysis recorded a
    // checkpoint there.
    let uncommitted = format!("select 1;\nbegin;\n{typed}");
    analysed(&uncommitted);
    let uncommitted = uncommitted.replace("ab int", "abc int");
    assert_eq!(analysed(&uncommitted).0, 202);
    let uncommitted = uncommitted.replace("abc int", "abcd int");
    assert_eq!(analysed(&uncommitted).0, 201);
    let committed = format!("{uncommitted}commit;\n");
    let (count, diagnostics) = analysed(&committed);
    assert_eq!(count, 202);
    assert!(
        !diagnostics
            .iter()
            .any(|diagnostic| diagnostic.contains("banUncommittedTransaction")),
        "{diagnostics:?}"
    );

    // A trigger function looks for its triggers and their tables in the statements after it. An
    // edit of another statement resumes at the edit; one of a statement that it looked for
    // resumes before the function.
    let ahead = format!(
        "create function ahead() returns trigger language plpgsql as $$ begin new.id := 1; return new; end $$;\n{typed}"
    );
    analysed(&ahead);
    let ahead = ahead.replace("ab int", "abc int");
    analysed(&ahead);
    let ahead = ahead.replace("abc int", "abcd int");
    assert_eq!(analysed(&ahead).0, 20);
    let trigger =
        "create trigger ahead before insert on t1 for each row execute function ahead();\n";
    let ahead = format!("{ahead}{trigger}");
    assert!(analysed(&ahead).0 > 200);
    // The table of the trigger, whose name it looks for now.
    let ahead = format!("{ahead}select 1;\n");
    analysed(&ahead);
    let ahead = format!("{ahead}select 2;\n");
    assert!(analysed(&ahead).0 < 5);
    let ahead = format!("{ahead}alter table t1 add column late int;\n");
    assert!(analysed(&ahead).0 > 200);
    // Without the trigger again.
    let ahead = ahead.replace(trigger, "");
    assert!(analysed(&ahead).0 > 200);
}

/// After edits anywhere in the file, hover and inlay hints that resume from checkpoints give
/// the same results as on a document that is walked from its start.
#[pgls_test_utils::db_test]
async fn walks_from_checkpoints_match_full_walks(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Dbmate),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let edited = PgLSPath::new("20250301120000_edited.sql");
    let fresh = PgLSPath::new("20250301120000_fresh.sql");

    let mut statements: Vec<String> = vec!["-- migrate:up".into()];
    for i in 0..30 {
        statements.push(format!("create table eq_t{i} (id int, name text);"));
        statements.push(format!(
            "create function eq_f{i}(a int, b text) returns int language sql as 'select a';"
        ));
        statements.push(format!("select eq_f{i}(id, name) from eq_t{i};"));
        if i % 10 == 9 {
            statements.push("-- migrate:down".into());
            statements.push(format!("alter table eq_t{i} add column down_only int;"));
            statements.push("create tabel eq_unparsed (id int);".into());
            statements.push("-- migrate:up".into());
        }
    }
    // Statements at the end that use objects of the whole file.
    for i in [1, 9, 10, 25] {
        statements.push(format!("select eq_f{i}(1, 'x'), * from eq_t{i};"));
    }
    let render = |statements: &[String]| statements.join("\n") + "\n";

    // Requests on the statements from `from` on.
    let requests = |path: &PgLSPath, content: &str, from: usize| {
        let mut results = Vec::new();
        for (offset, _) in content
            .rmatch_indices("from eq_t")
            .filter(|(o, _)| *o >= from)
        {
            // On the table name, from the end of the file, so that the requests don't only
            // resume from the checkpoints that the requests before them recorded.
            let blocks = workspace
                .on_hover(OnHoverParams {
                    generation: None,
                    project_key,
                    path: path.clone(),
                    position: u32::try_from(offset + 7).unwrap().into(),
                })
                .expect("Unable to hover")
                .markdown_blocks;
            results.push(blocks.join("\n"));
        }
        let hints = workspace
            .pull_inlay_hints(PullInlayHintsParams {
                generation: None,
                project_key,
                path: path.clone(),
                range: TextRange::new(
                    u32::try_from(from).unwrap().into(),
                    u32::try_from(content.len()).unwrap().into(),
                ),
            })
            .expect("Unable to pull inlay hints")
            .hints;
        results.extend(
            hints
                .iter()
                .map(|hint| format!("{}@{}", hint.label, u32::from(hint.offset))),
        );
        let tokens = workspace
            .pull_semantic_tokens(PullSemanticTokensParams {
                generation: None,
                project_key,
                path: path.clone(),
                range: Some(TextRange::new(
                    u32::try_from(from).unwrap().into(),
                    u32::try_from(content.len()).unwrap().into(),
                )),
            })
            .expect("Unable to pull semantic tokens")
            .tokens;
        results.extend(
            tokens
                .iter()
                .map(|token| format!("{:?}@{:?}", token.kind, token.range)),
        );
        results
    };

    let content = render(&statements);
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: edited.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let results = requests(&edited, &content, content.len() / 2);
    assert!(
        results.iter().any(|result| result.starts_with("a:")),
        "{results:?}"
    );
    assert!(
        results.iter().any(|result| result.contains("- name: text")),
        "{results:?}"
    );

    // Edits early, in the middle and late in the file, and twice in a row at the same place, with
    // requests at and after them.
    let edits: [(usize, &str); 8] = [
        (4, "create table eq_t1 (id int, name text, extra int);"),
        (
            5,
            "create function eq_f1(x int, y text) returns int language sql as 'select x';",
        ),
        (
            5,
            "create function eq_f1(xx int, y text) returns int language sql as 'select xx';",
        ),
        (
            36,
            "create function eq_f10(c int, d text) returns int language sql as 'select c';",
        ),
        (32, "alter table eq_t9 drop column name;"),
        (33, "create table eq_unparsed (id int);"),
        (84, "create table eq_t25 (id int);"),
        (84, "create table eq_t25 (id bigint);"),
    ];
    for (version, (i, statement)) in edits.into_iter().enumerate() {
        // Each edit changes a statement of the same kind.
        assert_eq!(statements[i].split(' ').next(), statement.split(' ').next(),);
        statements[i] = statement.to_string();
        let content = render(&statements);
        workspace
            .change_file(crate::workspace::ChangeFileParams {
                project_key,
                path: edited.clone(),
                content: content.clone(),
                version: i32::try_from(version).unwrap() + 2,
            })
            .expect("Unable to change test file");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: fresh.clone(),
                content: content.clone(),
                version: 1,
            })
            .expect("Unable to open test file");

        let edit_offset = content.find(statement).unwrap();
        for from in [edit_offset, content.len() / 2, content.len() * 3 / 4] {
            assert_eq!(
                requests(&edited, &content, from),
                requests(&fresh, &content, from),
                "after editing statement {i}, from {from}"
            );
            // The fresh document walks from its start for every request.
            workspace
                .close_file(crate::workspace::CloseFileParams {
                    project_key,
                    path: fresh.clone(),
                })
                .expect("Unable to close test file");
            workspace
                .open_file(OpenFileParams {
                    project_key,
                    path: fresh.clone(),
                    content: content.clone(),
                    version: 1,
                })
                .expect("Unable to open test file");
        }
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: fresh.clone(),
            })
            .expect("Unable to close test file");
    }
}

/// A request keeps working on the version of the document it started with, while an edit
/// replaces it. A walk of the outdated version stops and leaves nothing in the shared cache.
#[pgls_test_utils::db_test]
async fn test_editor_requests_use_document_snapshots(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "create table items (id int);\nselect id from items;\n".repeat(100);
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");

    let settings = workspace.settings();
    let settings = settings
        .get_settings_for_path(project_key, path.as_path())
        .map(|settings| settings.settings());
    let snapshot = workspace
        .database_snapshot(settings.unwrap(), workspace.now())
        .expect("a database snapshot");
    let outdated = workspace.document(&path).expect("an open document");
    let request = workspace.editor_request(project_key, &path, settings, snapshot, &outdated);

    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            version: 2,
            content: format!("{content}select 1;\n"),
        })
        .expect("Unable to change test file");
    assert_eq!(outdated.get_document_content(), content);

    let everything = TextRange::up_to(TextSize::of(content.as_str()));
    assert!(
        workspace
            .resolved_statements(&request, &outdated, everything)
            .is_empty()
    );
    let stats = workspace.document_cache_stats(&path).unwrap();
    assert_eq!(
        (stats.resolved_statements, stats.walk_checkpoints),
        (0, 0),
        "{stats:?}"
    );
    let current = workspace.document(&path).expect("an open document");
    assert_eq!(
        workspace
            .resolved_statements(&request, &current, everything)
            .len(),
        200
    );
}

/// A cancelled request stops walking, and the next one gets everything.
#[pgls_test_utils::db_test]
async fn test_cancelled_requests_stop_walking(test_db: PgPool) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "create table items (id int);\nselect id from items;\n".repeat(100),
            version: 1,
        })
        .expect("Unable to open test file");
    let tokens = || {
        workspace
            .pull_semantic_tokens(PullSemanticTokensParams {
                generation: None,
                project_key,
                path: path.clone(),
                range: None,
            })
            .expect("Unable to pull semantic tokens")
            .tokens
            .len()
    };
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert_eq!(crate::cancellation::with_cancellation(cancelled, tokens), 0);
    assert_eq!(tokens(), 300);
}

/// Cancelled diagnostics and code actions stop analysing the document.
#[tokio::test]
async fn test_cancelled_analysis_stops() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let content = "alter table items drop column name;\n".repeat(200);
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let diagnostics = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 1_000,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
            .len()
    };
    let cancelled = || Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert_eq!(
        crate::cancellation::with_cancellation(cancelled(), diagnostics),
        0
    );
    assert!(diagnostics() >= 200);

    let last = TextSize::of(content.as_str()) - TextSize::from(10);
    let actions = || {
        workspace
            .pull_code_actions(crate::features::code_actions::CodeActionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                cursor_position: last,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull code actions")
            .actions
            .into_iter()
            .filter(|action| matches!(&action.kind, CodeActionKind::Edit(_)))
            .count()
    };
    // The analysis of the diagnostics is cached, so the code actions don't analyse again.
    assert!(crate::cancellation::with_cancellation(cancelled(), actions) > 0);
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            version: 2,
            content: format!("{content}select 1;\n"),
        })
        .expect("Unable to change test file");
    assert_eq!(
        crate::cancellation::with_cancellation(cancelled(), actions),
        0
    );
    assert!(actions() > 0);
}

/// An edit while the diagnostics of the previous version are computed doesn't wait for them.
/// The analysis checks whether the document changed, which needs the documents, so an edit that
/// waited for the analysis while it holds the documents would never finish.
#[test]
fn test_edit_during_analysis_does_not_wait_for_it() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let workspace = Arc::new(workspace);
    let diagnostics = move |workspace: &WorkspaceServer, path: PgLSPath| {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path,
                categories: RuleCategories::all(),
                max_diagnostics: 1_000,
                only: vec![],
                skip: vec![],
            })
            .expect("Unable to pull diagnostics")
            .diagnostics
    };
    // The first diagnostics also look for the database, which takes a while.
    let warm_up = PgLSPath::new("warm_up.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: warm_up.clone(),
            content: "select 1;".into(),
            version: 1,
        })
        .expect("Unable to open test file");
    diagnostics(&workspace, warm_up);

    let path = PgLSPath::new("test.sql");
    // Enough to analyse for longer than the wait below in release too, and less than the 1 MB a file may have.
    let content = "alter table items drop column name;\n".repeat(25_000);
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let analysis = std::thread::spawn({
        let (workspace, path) = (Arc::clone(&workspace), path.clone());
        move || diagnostics(&workspace, path)
    });
    // Let the analysis start.
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !analysis.is_finished(),
        "the analysis took less than the wait"
    );

    let (changed, edit) = std::sync::mpsc::channel();
    std::thread::spawn({
        let workspace = Arc::clone(&workspace);
        move || {
            workspace
                .change_file(crate::workspace::ChangeFileParams {
                    project_key,
                    path,
                    version: 2,
                    content: format!("{content}select 1;\n"),
                })
                .expect("Unable to change test file");
            changed.send(()).unwrap();
        }
    });
    edit.recv_timeout(std::time::Duration::from_secs(30))
        .expect("the edit waited for the analysis of the previous version");
    // The analysis stopped, since the document changed.
    assert!(analysis.join().expect("the analysis panicked").is_empty());
}

/// Whether a statement runs in an implicit transaction block depends on the query it is in,
/// also on its statements after it. Cached walks see the blocks like a walk from the start.
#[pgls_test_utils::db_test]
async fn cached_walks_see_the_implicit_blocks_of_queries(test_db: PgPool) {
    test_db
        .execute(
            "create schema alt; create table public.t (pub_col int); create table alt.t (alt_col int);",
        )
        .await
        .expect("setup sql failed");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Goose),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let edited = PgLSPath::new("20250301120000_edited.sql");
    let fresh = PgLSPath::new("20250301120000_fresh.sql");

    let open = |path: &PgLSPath, content: &str| {
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
    };
    // Hover on the table of the `nth` `from t`.
    let hover = |path: &PgLSPath, content: &str, nth: usize| {
        let (offset, _) = content.match_indices("from t").nth(nth).expect("needle");
        workspace
            .on_hover(OnHoverParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: u32::try_from(offset + 5).unwrap().into(),
            })
            .expect("Unable to hover")
            .markdown_blocks
            .join("\n")
    };
    let fresh_hover = |content: &str, nth: usize| {
        open(&fresh, content);
        let blocks = hover(&fresh, content, nth);
        workspace
            .close_file(crate::workspace::CloseFileParams {
                project_key,
                path: fresh.clone(),
            })
            .expect("Unable to close test file");
        blocks
    };

    // `SET LOCAL` only lasts until the end of the implicit block of its query. Without
    // `StatementEnd`, the statements are sent one by one, and it does nothing.
    let unfinished = "-- +goose NO TRANSACTION\n-- +goose Up\n-- +goose StatementBegin\nset local search_path = alt;\nselect * from t;\n";
    open(&edited, unfinished);
    let blocks = hover(&edited, unfinished, 0);
    assert!(blocks.contains("pub_col"), "{blocks}");
    // Ending the block after the statement puts it in the implicit block.
    let finished = format!("{unfinished}-- +goose StatementEnd\nselect * from t;\n");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: edited.clone(),
            content: finished.clone(),
            version: 2,
        })
        .expect("Unable to change test file");
    let blocks = hover(&edited, &finished, 0);
    assert!(blocks.contains("alt_col"), "{blocks}");
    assert_eq!(blocks, fresh_hover(&finished, 0));

    // The hover in the block recorded a checkpoint in it. The walk to the statement after the
    // block resumes from it, and counts the statements of the block before the checkpoint: the
    // block ends before that statement.
    let blocks = hover(&edited, &finished, 1);
    assert!(blocks.contains("pub_col"), "{blocks}");
    assert_eq!(blocks, fresh_hover(&finished, 1));

    // That hover recorded a checkpoint before the statement after the block, where the block
    // hasn't ended yet. After an edit in the statement, the walk resumes from it.
    let edited_after = format!("{unfinished}-- +goose StatementEnd\nselect *  from t;\n");
    workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: edited.clone(),
            content: edited_after.clone(),
            version: 3,
        })
        .expect("Unable to change test file");
    let blocks = hover(&edited, &edited_after, 1);
    assert!(blocks.contains("pub_col"), "{blocks}");
    assert_eq!(blocks, fresh_hover(&edited_after, 1));
}

/// A request on a document that was closed and opened again is outdated, also if it has the same
/// content and version.
#[test]
fn requests_on_a_reopened_document_are_outdated() {
    let (workspace, project_key) =
        get_test_workspace(None).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    let open = || {
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "select 1;".into(),
                version: 1,
            })
            .expect("Unable to open test file");
    };

    open();
    let doc = workspace.document(&path).expect("an open document");
    assert!(!workspace.is_outdated(&path, &doc));
    workspace
        .close_file(crate::workspace::CloseFileParams {
            project_key,
            path: path.clone(),
        })
        .expect("Unable to close test file");
    open();
    assert!(workspace.is_outdated(&path, &doc));
}

/// A cancelled formatting request stops formatting, and the next one formats the document.
#[tokio::test]
async fn test_cancelled_formatting_stops() {
    let content = "SELECT   1;\n".repeat(200);
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        format: Some(PartialFormatConfiguration {
            enabled: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.clone(),
            version: 1,
        })
        .expect("Unable to open test file");
    let format = || {
        workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key,
                path: path.clone(),
                range: None,
            })
            .expect("Unable to pull formatting")
    };

    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let result = crate::cancellation::with_cancellation(cancelled, format);
    assert_eq!(result.formatted, result.original);
    assert!(result.statements.is_empty());
    assert_eq!(format().formatted, "select 1;\n".repeat(200));
}

/// Settings that change while a file is formatted, like when the configuration is loaded right after
/// the file was opened, don't leave it as written: it is formatted with the new ones. An edit fails
/// the request instead, whose edits would be of the previous text.
#[tokio::test]
async fn test_formatting_starts_again_with_new_settings() {
    const STATEMENTS: usize = 5_000;
    let content: String = (0..STATEMENTS)
        .map(|n| format!("Select   {n};\n"))
        .collect();
    let configuration = |keyword_case: &str| -> PartialConfiguration {
        serde_json::from_str(&format!(
            r#"{{ "db": {{ "disableConnection": true }}, "format": {{ "enabled": true, "keywordCase": "{keyword_case}" }} }}"#
        ))
        .unwrap()
    };
    let formatted = |select: &str| -> String {
        (0..STATEMENTS)
            .map(|n| format!("{select} {n};\n"))
            .collect()
    };

    for edit in [false, true] {
        let (workspace, project_key) = get_test_workspace(Some(configuration("lower")))
            .expect("Unable to create test workspace");
        let path = PgLSPath::new("test.sql");
        let generation = workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.clone(),
                version: 1,
            })
            .expect("Unable to open test file")
            .generation;
        let result = std::thread::scope(|scope| {
            let formatting = scope.spawn(|| {
                workspace.pull_file_formatting(PullFileFormattingParams {
                    generation,
                    project_key,
                    path: path.clone(),
                    range: None,
                })
            });
            // The formatting parses each statement before it prints the first one.
            let is_parsing = || {
                workspace
                    .document_cache_stats(&path)
                    .is_some_and(|stats| stats.parse_results > 0)
            };
            while !is_parsing() && !formatting.is_finished() {
                std::thread::yield_now();
            }
            if edit {
                workspace
                    .change_file(crate::workspace::ChangeFileParams {
                        project_key,
                        path: path.clone(),
                        version: 2,
                        content: format!("{content}select 1;\n"),
                    })
                    .expect("Unable to change test file");
            } else {
                workspace
                    .update_settings(UpdateSettingsParams {
                        project_key,
                        configuration: configuration("upper"),
                        vcs_base_path: None,
                        gitignore_matches: vec![],
                        workspace_directory: None,
                        replace: false,
                    })
                    .expect("Unable to update settings");
                // The next request on the file gives it the new settings.
                drop(workspace.snapshot(project_key, &path));
            }
            formatting.join().expect("the formatting panicked")
        });
        if edit {
            assert!(matches!(result, Err(WorkspaceError::DocumentChanged(_))));
        } else {
            let result = result.expect("Unable to pull formatting");
            assert!(result.formatted == formatted("SELECT"));
        }
    }
}

/// A workspace without a database connection, with `configuration` on top of the defaults.
fn get_offline_test_workspace(configuration: &str) -> (WorkspaceServer, ProjectKey) {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_str::<PartialConfiguration>(r#"{ "db": { "disableConnection": true } }"#)
            .unwrap(),
    );
    conf.merge_with(serde_json::from_str::<PartialConfiguration>(configuration).unwrap());
    get_test_workspace(Some(conf)).expect("Unable to create test workspace")
}

/// The categories of the syntax errors and the `banDropColumn` diagnostics of a file with
/// `content`, which is opened if it isn't yet.
fn diagnostic_categories(
    workspace: &WorkspaceServer,
    project_key: ProjectKey,
    path: &str,
    content: &str,
) -> Vec<&'static str> {
    let path = PgLSPath::new(path);
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .unwrap();
    workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec!["banDropColumn".parse().unwrap()],
            skip: vec![],
        })
        .unwrap()
        .diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.category().map(|category| category.name()))
        .collect()
}

#[test]
fn linter_ignore_and_include_select_the_linted_files() {
    let drop_column = "alter table users drop column name;";
    let (workspace, project_key) =
        get_offline_test_workspace(r#"{ "linter": { "ignore": ["legacy.sql"] } }"#);
    assert_eq!(
        diagnostic_categories(&workspace, project_key, "legacy.sql", drop_column),
        Vec::<&str>::new()
    );
    assert_eq!(
        diagnostic_categories(&workspace, project_key, "new.sql", drop_column),
        vec!["lint/banDropColumn"]
    );
    // Syntax errors are still reported in a file that isn't linted.
    assert!(
        !diagnostic_categories(&workspace, project_key, "old/legacy.sql", "seect 1;").is_empty()
    );

    let (workspace, project_key) =
        get_offline_test_workspace(r#"{ "linter": { "include": ["linted.sql"] } }"#);
    assert_eq!(
        diagnostic_categories(&workspace, project_key, "other.sql", drop_column),
        Vec::<&str>::new()
    );
    assert_eq!(
        diagnostic_categories(&workspace, project_key, "linted.sql", drop_column),
        vec!["lint/banDropColumn"]
    );
}

/// The formatter is on by default: a configuration without a `format` section formats, and
/// `"enabled": false` turns it off.
#[test]
fn a_configuration_without_a_format_section_formats() {
    let format = |configuration: &str| {
        let configuration = serde_json::from_str::<PartialConfiguration>(configuration).unwrap();
        let (workspace, project_key) =
            get_test_workspace(Some(configuration)).expect("Unable to create test workspace");
        let path = PgLSPath::new("test.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "SELECT   1;".into(),
                version: 1,
            })
            .unwrap();
        workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key,
                path,
                range: None,
            })
            .unwrap()
            .statements
            .len()
    };
    assert_eq!(format(r#"{ "db": { "disableConnection": true } }"#), 1);
    assert_eq!(
        format(r#"{ "db": { "disableConnection": true }, "format": { "enabled": false } }"#),
        0
    );
}

#[test]
fn format_ignore_and_include_select_the_formatted_files() {
    let format = |configuration: &str, path: &str| {
        let (workspace, project_key) = get_offline_test_workspace(configuration);
        let path = PgLSPath::new(path);
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "SELECT   1;".into(),
                version: 1,
            })
            .unwrap();
        workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key,
                path,
                range: None,
            })
            .unwrap()
            .statements
            .len()
    };
    let ignore = r#"{ "format": { "enabled": true, "ignore": ["ignored.sql"] } }"#;
    assert_eq!(format(ignore, "ignored.sql"), 0);
    assert_eq!(format(ignore, "formatted.sql"), 1);
    let include = r#"{ "format": { "enabled": true, "include": ["formatted.sql"] } }"#;
    assert_eq!(format(include, "other.sql"), 0);
    assert_eq!(format(include, "formatted.sql"), 1);
}

/// The settings only decide whether an open file is checked, not whether the workspace has its
/// text: it follows the client's edits while they ignore the file, and closes it.
#[test]
fn ignored_files_keep_the_text_of_the_client() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(serde_json::from_str(r#"{ "files": { "ignore": ["a.sql"] } }"#).unwrap());
    let (workspace, project_key) = get_test_workspace(Some(conf)).unwrap();
    let path = PgLSPath::new("a.sql");
    let content = |generation| {
        workspace.get_file_content(crate::workspace::GetFileContentParams {
            generation,
            project_key,
            path: path.clone(),
        })
    };

    let opened = workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "select 1;".into(),
            version: 1,
        })
        .unwrap();
    assert_eq!(content(opened.generation).unwrap(), "select 1;");

    let changed = workspace
        .change_file(crate::workspace::ChangeFileParams {
            project_key,
            path: path.clone(),
            content: "alter table users drop column name;".into(),
            version: 2,
        })
        .unwrap();
    assert!(changed.generation.is_some());
    assert_eq!(
        content(changed.generation).unwrap(),
        "alter table users drop column name;"
    );
    let pulled = workspace
        .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
            project_key,
            path: path.clone(),
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .unwrap();
    assert!(pulled.diagnostics.is_empty());

    workspace
        .close_file(crate::workspace::CloseFileParams {
            project_key,
            path: path.clone(),
        })
        .unwrap();
    assert!(content(None).is_err());
}

#[test]
fn files_larger_than_max_size_are_not_checked() {
    let (workspace, project_key) = get_offline_test_workspace(r#"{ "files": { "maxSize": 40 } }"#);
    let path = PgLSPath::new("test.sql");
    let large = "alter table users drop column name;\nselect 1;";
    let small = "alter table users drop column name;";
    let pull = || {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec!["banDropColumn".parse().unwrap()],
                skip: vec![],
            })
            .unwrap()
            .diagnostics
    };
    let change = |content: &str, version: i32| {
        workspace
            .change_file(crate::workspace::ChangeFileParams {
                project_key,
                path: path.clone(),
                version,
                content: content.into(),
            })
            .unwrap();
    };

    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: large.into(),
            version: 1,
        })
        .unwrap();
    let diagnostics = pull();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].category().map(|category| category.name()),
        Some("internalError/fs")
    );
    assert_eq!(diagnostics[0].severity(), Severity::Warning);
    // The file keeps its content, but has no statements.
    assert_eq!(
        workspace
            .get_file_content(crate::workspace::GetFileContentParams {
                generation: None,
                project_key,
                path: path.clone(),
            })
            .unwrap(),
        large
    );
    assert!(
        workspace
            .get_completions(crate::features::completions::GetCompletionsParams {
                generation: None,
                project_key,
                path: path.clone(),
                position: TextSize::from(7),
            })
            .unwrap()
            .items
            .is_empty()
    );

    change(small, 2);
    let categories: Vec<_> = pull()
        .iter()
        .filter_map(|diagnostic| diagnostic.category().map(|category| category.name()))
        .collect();
    assert_eq!(categories, vec!["lint/banDropColumn"]);

    change(large, 3);
    let categories: Vec<_> = pull()
        .iter()
        .filter_map(|diagnostic| diagnostic.category().map(|category| category.name()))
        .collect();
    assert_eq!(categories, vec!["internalError/fs"]);

    // A larger limit applies to the open file.
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration: serde_json::from_str(r#"{ "files": { "maxSize": 1000 } }"#).unwrap(),
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .unwrap();
    let categories: Vec<_> = pull()
        .iter()
        .filter_map(|diagnostic| diagnostic.category().map(|category| category.name()))
        .collect();
    assert_eq!(categories, vec!["lint/banDropColumn"]);
}

#[test]
fn max_diagnostics_keeps_the_most_severe_diagnostics() {
    let (workspace, project_key) = get_offline_test_workspace("{}");
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: "alter table a drop column x;\nalter table b drop column y;\nseect 1;\nalter table c drop column z;".into(),
            version: 1,
        })
        .unwrap();
    let pull = |max_diagnostics| {
        workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics,
                only: vec!["banDropColumn".parse().unwrap()],
                skip: vec![],
            })
            .unwrap()
    };

    let all = pull(100);
    assert_eq!(all.diagnostics.len(), 4);
    assert_eq!(all.skipped_diagnostics, 0);

    let first = |severity| {
        all.diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity() == severity)
            .map(|diagnostic| (severity, diagnostic.location().span))
            .unwrap()
    };
    let limited = pull(2);
    assert_eq!(limited.skipped_diagnostics, 2);
    let kept: Vec<_> = limited
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.severity(), diagnostic.location().span))
        .collect();
    assert_eq!(
        kept,
        vec![first(Severity::Error), first(Severity::Warning)],
        "{all:?}"
    );

    let none = pull(0);
    assert!(none.diagnostics.is_empty());
    assert_eq!(none.skipped_diagnostics, 4);
}

impl WorkspaceServer {
    /// A workspace with a project for `test_db` that runs pglinter, but not splinter, in the
    /// database linting.
    fn with_pglinter_only(test_db: &PgPool) -> (Self, ProjectKey) {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                database: Some(
                    test_db
                        .connect_options()
                        .get_database()
                        .unwrap()
                        .to_string(),
                ),
                ..Default::default()
            }),
            splinter: Some(PartialSplinterConfiguration {
                enabled: Some(false),
                ..Default::default()
            }),
            pglinter: Some(PartialPglinterConfiguration {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        });
        get_test_workspace(Some(conf)).expect("Unable to create test workspace")
    }

    /// The categories of the database diagnostics of the project.
    fn db_diagnostic_categories(&self, project_key: ProjectKey) -> Vec<String> {
        self.pull_db_diagnostics(PullDatabaseDiagnosticsParams {
            project_key,
            categories: RuleCategories::all(),
            max_diagnostics: 100,
            only: vec![],
            skip: vec![],
        })
        .expect("Unable to pull database diagnostics")
        .diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.category())
        .map(|category| category.name().to_string())
        .collect()
    }
}

/// With `pglinter.enabled`, the database linting reports pglinter's violations. Only the Linux
/// test database has the extension.
#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn test_pull_db_diagnostics_runs_pglinter(test_db: PgPool) {
    test_db
        .execute(
            "create extension if not exists pglinter;
            create table public.no_primary_key (name text);",
        )
        .await
        .expect("Unable to set up the database");
    let (workspace, project_key) = WorkspaceServer::with_pglinter_only(&test_db);

    let categories = workspace.db_diagnostic_categories(project_key);

    assert!(
        categories
            .iter()
            .any(|category| category == "pglinter/base/howManyTableWithoutPrimaryKey"),
        "{categories:?}"
    );
    assert!(
        categories
            .iter()
            .all(|category| category.starts_with("pglinter/")),
        "{categories:?}"
    );
}

/// With `pglinter.enabled` and a database without the extension, the database linting reports
/// that it is missing. The snapshot lists the extensions that the server has available, so the
/// extension being available must not count as installed.
#[pgls_test_utils::db_test]
async fn test_pull_db_diagnostics_pglinter_not_installed(test_db: PgPool) {
    test_db
        .execute("drop extension if exists pglinter;")
        .await
        .expect("Unable to drop pglinter");
    let (workspace, project_key) = WorkspaceServer::with_pglinter_only(&test_db);

    assert_eq!(
        workspace.db_diagnostic_categories(project_key),
        ["pglinter/extensionNotInstalled"]
    );
}

/// Splinter alone runs on one connection: the database snapshot, which only pglinter needs, isn't
/// loaded.
#[pgls_test_utils::db_test]
async fn test_pull_db_diagnostics_runs_splinter_on_one_connection(test_db: PgPool) {
    test_db
        .execute("create table public.no_primary_key (name text);")
        .await
        .expect("Unable to set up the database");
    let (workspace, project_key) = get_test_workspace_with_database(&test_db);

    let categories = workspace.db_diagnostic_categories(project_key);

    assert_eq!(categories, ["splinter/performance/noPrimaryKey"]);
    let connections: Vec<_> = workspace
        .database
        .cached_pools()
        .iter()
        .map(|pools| (pools.pool.size(), pools.statement_pool.size()))
        .collect();
    assert_eq!(connections, [(1, 0)]);
}

/// With every rule off, the database linting doesn't use the database, so one that can't be
/// reached is no error.
#[test]
fn test_pull_db_diagnostics_without_rules_skips_the_database() {
    let mut conf = PartialConfiguration::init();
    conf.merge_with(
        serde_json::from_value(serde_json::json!({
            "db": { "connectionString": "postgres://x:x@127.0.0.1:1/none", "connTimeoutSecs": 1 },
            "splinter": {
                "rules": { "performance": { "all": false }, "security": { "all": false } }
            },
            "pglinter": {
                "enabled": true,
                "rules": {
                    "base": { "all": false },
                    "cluster": { "all": false },
                    "schema": { "all": false }
                }
            }
        }))
        .expect("a valid configuration"),
    );
    let (workspace, project_key) =
        get_test_workspace(Some(conf)).expect("Unable to create test workspace");

    assert!(workspace.db_diagnostic_categories(project_key).is_empty());
    assert_eq!(workspace.database.pool_count(), 0);
}

/// A file open in a workspace connected to the test database, for go to definition and find
/// references.
struct NavigationFile {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    path: PgLSPath,
    content: String,
}

impl NavigationFile {
    fn open(test_db: &PgPool, content: &str) -> Self {
        let mut conf = PartialConfiguration::init();
        conf.merge_with(PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                database: Some(
                    test_db
                        .connect_options()
                        .get_database()
                        .unwrap()
                        .to_string(),
                ),
                ..Default::default()
            }),
            ..Default::default()
        });
        let (workspace, project_key) =
            get_test_workspace(Some(conf)).expect("Unable to create test workspace");
        let file = Self {
            workspace,
            project_key,
            path: PgLSPath::new("test.sql"),
            content: content.to_owned(),
        };
        file.workspace
            .open_file(OpenFileParams {
                project_key,
                path: file.path.clone(),
                content: content.into(),
                version: 1,
            })
            .expect("Unable to open test file");
        file
    }

    /// The offset of the `n`th occurrence of `needle`, counted from 0.
    fn at(&self, needle: &str, n: usize) -> TextSize {
        let (offset, _) = self
            .content
            .match_indices(needle)
            .nth(n)
            .unwrap_or_else(|| panic!("no occurrence {n} of {needle:?}"));
        TextSize::try_from(offset).unwrap()
    }

    /// Each range with the line it starts on, counted from 0, and its text.
    fn texts(&self, ranges: impl IntoIterator<Item = TextRange>) -> Vec<(usize, &str)> {
        ranges
            .into_iter()
            .map(|range| {
                let line = self.content[..usize::from(range.start())]
                    .matches('\n')
                    .count();
                (line, &self.content[range])
            })
            .collect()
    }

    fn definition(&self, position: TextSize) -> Vec<(usize, &str)> {
        let result = self
            .workspace
            .go_to_definition(GoToDefinitionParams {
                project_key: self.project_key,
                path: self.path.clone(),
                position,
                generation: None,
            })
            .expect("Unable to go to the definition");
        self.texts(result)
    }

    fn references(&self, position: TextSize, include_declaration: bool) -> Vec<(usize, &str)> {
        let result = self
            .workspace
            .find_references(FindReferencesParams {
                project_key: self.project_key,
                path: self.path.clone(),
                position,
                include_declaration,
                generation: None,
            })
            .expect("Unable to find references");
        self.texts(result)
    }
}

#[pgls_test_utils::db_test]
async fn definition_and_references_of_plpgsql_parameters(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function add(a int, \"B\" int) returns int language plpgsql as $$
begin
  return a + \"B\" + add.a + $1;
end $$;
",
    );
    // From a use, by name, qualified by the function's name and by number.
    let qualified = file.at("add.a", 0) + TextSize::from(4);
    for position in [file.at("a +", 0), qualified, file.at("$1", 0)] {
        assert_eq!(file.definition(position), [(0, "a")]);
    }
    // The function's name is the label of its own block.
    assert_eq!(file.definition(file.at("add.a", 0)), [(0, "add")]);
    assert_eq!(file.definition(file.at("\"B\" +", 0)), [(0, "\"B\"")]);
    // From the declaration.
    assert_eq!(
        file.references(file.at("a int", 0), true),
        [(0, "a"), (2, "a"), (2, "add.a"), (2, "$1")]
    );
    assert_eq!(
        file.references(file.at("a int", 0), false),
        [(2, "a"), (2, "add.a"), (2, "$1")]
    );
}

#[pgls_test_utils::db_test]
async fn definition_and_references_of_plpgsql_variables(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function f(n int) returns int language plpgsql as $$
<<outer>>
declare
  total int := n;
  step int default 2;
begin
  if total > step then
    return total * step;
  end if;
  return outer.total;
end $$;
",
    );
    assert_eq!(file.definition(file.at("total >", 0)), [(3, "total")]);
    assert_eq!(file.definition(file.at("step;", 0)), [(4, "step")]);
    assert_eq!(
        file.definition(file.at("outer.total", 0) + TextSize::from(6)),
        [(3, "total")]
    );
    assert_eq!(
        file.references(file.at("total", 0), true),
        [(3, "total"), (6, "total"), (7, "total"), (9, "outer.total")]
    );
    // The parameter in a variable's default.
    assert_eq!(
        file.definition(file.at(":= n", 0) + TextSize::from(3)),
        [(0, "n")]
    );
}

#[pgls_test_utils::db_test]
async fn definition_and_references_of_shadowed_plpgsql_variables(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function f() returns int language plpgsql as $$
declare
  x int := 1;
begin
  declare
    x int := 2;
  begin
    return x;
  end;
  return x;
end $$;
",
    );
    assert_eq!(file.definition(file.at("x;", 0)), [(5, "x")]);
    assert_eq!(file.definition(file.at("x;", 1)), [(2, "x")]);
    assert_eq!(
        file.references(file.at("x int", 1), true),
        [(5, "x"), (7, "x")]
    );
    assert_eq!(
        file.references(file.at("x int", 0), true),
        [(2, "x"), (9, "x")]
    );
}

#[pgls_test_utils::db_test]
async fn definition_of_plpgsql_loop_variables(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function f(n int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  for i in 1..n loop
    total := total + i;
  end loop;
  return total;
end $$;
",
    );
    assert_eq!(file.definition(file.at("i;", 0)), [(4, "i")]);
    assert_eq!(
        file.references(file.at("i in", 0), true),
        [(4, "i"), (5, "i")]
    );
}

/// The variables of a `DO` block, which has no parameters, like those of a function.
#[pgls_test_utils::db_test]
async fn definition_and_references_of_variables_in_a_do_block(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "do $$
declare
  total int := 0;
begin
  for i in 1..3 loop
    total := total + i;
  end loop;
  raise notice '%', total;
end $$;
",
    );
    assert_eq!(file.definition(file.at("total + i", 0)), [(2, "total")]);
    assert_eq!(file.definition(file.at("i;", 0)), [(4, "i")]);
    assert_eq!(
        file.references(file.at("total", 0), true),
        [(2, "total"), (5, "total"), (5, "total"), (7, "total")]
    );
}

/// The targets of assignments, `INTO`, query loops and `GET DIAGNOSTICS` are references too.
#[pgls_test_utils::db_test]
async fn references_of_plpgsql_variables_include_writes(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create table items (id int, price int);
create function f(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  r record;
  c int;
begin
  total := n;
  blk.total = total + 1;
  select sum(price) into total from items;
  execute 'select 1' into strict total;
  for r in select * from items loop
    r.price := 1;
  end loop;
  get diagnostics c = row_count;
  return total;
end $$;
",
    );
    assert_eq!(
        file.references(file.at("total int", 0), true),
        [
            (4, "total"),
            (8, "total"),
            (9, "blk.total"),
            (9, "total"),
            (10, "total"),
            (11, "total"),
            (16, "total"),
        ]
    );
    // From a write.
    assert_eq!(file.definition(file.at("total :=", 0)), [(4, "total")]);
    assert_eq!(
        file.definition(file.at("blk.total", 0) + TextSize::from(4)),
        [(4, "total")]
    );
    assert_eq!(file.definition(file.at("total from", 0)), [(4, "total")]);
    // A record as a loop variable, and its field as a target.
    assert_eq!(
        file.references(file.at("r in", 0), true),
        [(5, "r"), (12, "r"), (13, "r")]
    );
    assert_eq!(file.definition(file.at("c =", 0)), [(6, "c")]);
}

/// The cursors of `OPEN`, `FETCH`, `MOVE`, `CLOSE` and `FOR` loops, and the names and targets of
/// `ALIAS FOR` declarations, are references too.
#[pgls_test_utils::db_test]
async fn references_of_plpgsql_cursors_and_aliases(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create table cursor_items (id int, price int);
create function cursors(n int, rc refcursor) returns int language plpgsql as $$
<<blk>>
declare
  c cursor (p int) for select id from cursor_items where id > p;
  total int := 0;
  a alias for $1;
  t alias for blk.total;
begin
  open c(1);
  fetch c into total;
  fetch next from blk.c into total;
  move relative 2 in c;
  close c;
  for item in c(2) loop
    total := total + item.id;
  end loop;
  open rc for select 1;
  close rc;
  t := a;
  return total;
end $$;
",
    );
    assert_eq!(
        file.references(file.at("c cursor", 0), true),
        [
            (4, "c"),
            (9, "c"),
            (10, "c"),
            (11, "blk.c"),
            (12, "c"),
            (13, "c"),
            (14, "c"),
        ]
    );
    assert_eq!(file.definition(file.at("c;\n  for", 0)), [(4, "c")]);
    assert_eq!(
        file.definition(file.at("c into total;\n  move", 0)),
        [(4, "c")]
    );
    assert_eq!(file.definition(file.at("blk.c", 0)), [(2, "blk")]);
    assert_eq!(
        file.references(file.at("rc refcursor", 0), true),
        [(1, "rc"), (17, "rc"), (18, "rc")]
    );
    // An alias names its target where it is declared, and so does the target.
    assert_eq!(file.definition(file.at("t alias", 0)), [(5, "total")]);
    assert_eq!(file.definition(file.at("total;\nbegin", 0)), [(5, "total")]);
    // The label of a qualified target.
    assert_eq!(file.definition(file.at("blk.total", 0)), [(2, "blk")]);
    assert_eq!(file.definition(file.at("$1", 0)), [(1, "n")]);
    assert_eq!(
        file.references(file.at("total int", 0), true),
        [
            (5, "total"),
            (7, "t"),
            (7, "blk.total"),
            (10, "total"),
            (11, "total"),
            (15, "total"),
            (15, "total"),
            (19, "t"),
            (20, "total"),
        ]
    );
}

/// The function's name is the label of its own block, declared in its signature, and the
/// cursor's name that of its arguments in its query. The named arguments of `OPEN` and of a
/// `FOR` loop over a cursor reference the cursor's arguments, the label of `blk.total%TYPE` its
/// block, and an alias of a field of a record, which PL/pgSQL takes as the record, the record.
#[pgls_test_utils::db_test]
async fn references_of_plpgsql_function_labels_cursor_arguments_and_type_copies(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function named(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  c cursor (p int, q int) for select c.p + q;
  copy blk.total%type;
  r record;
  a alias for r.f;
begin
  named.n := named.n + 1;
  open c(q := 1, p => 2);
  close c;
  for item in c(p := 1, q := 2) loop
    total := total + item.p;
  end loop;
  select 1 as f into r;
  return a.f + copy;
end $$;
",
    );
    assert_eq!(file.definition(file.at("named.n :=", 0)), [(0, "named")]);
    assert_eq!(file.definition(file.at("named.n +", 0)), [(0, "named")]);
    assert_eq!(
        file.references(file.at("named", 0), true),
        [(0, "named"), (9, "named"), (9, "named")]
    );
    assert_eq!(file.definition(file.at("q := 1", 0)), [(4, "q")]);
    assert_eq!(file.definition(file.at("p => 2", 0)), [(4, "p")]);
    assert_eq!(file.definition(file.at("p := 1", 0)), [(4, "p")]);
    assert_eq!(
        file.references(file.at("p int", 0), true),
        [(4, "p"), (4, "c.p"), (10, "p"), (12, "p")]
    );
    assert_eq!(file.definition(file.at("c.p", 0)), [(4, "c")]);
    assert_eq!(
        file.references(file.at("c cursor", 0), true),
        [(4, "c"), (4, "c"), (10, "c"), (11, "c"), (12, "c")]
    );
    assert_eq!(file.definition(file.at("blk.total%type", 0)), [(1, "blk")]);
    assert_eq!(
        file.references(file.at("blk", 0), true),
        [(1, "blk"), (5, "blk")]
    );
    assert_eq!(file.definition(file.at("a alias", 0)), [(6, "r")]);
    assert_eq!(file.definition(file.at("r.f;", 0)), [(6, "r")]);
    assert_eq!(
        file.references(file.at("r record", 0), true),
        [(6, "r"), (7, "a"), (7, "r"), (15, "r"), (16, "a")]
    );
}

/// A `<<label>>` declares the label of its block or loop, and `EXIT`, `CONTINUE`, `END` and the
/// qualifier of a name reference it: in an expression, `outer.total`, and as a target,
/// `outer.total :=`. Two labels of the same name are two labels.
#[pgls_test_utils::db_test]
async fn definition_and_references_of_plpgsql_labels(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function f(n int) returns int language plpgsql as $$
<<top>>
declare
  total int := 0;
begin
  <<scan>>
  for i in 1..n loop
    continue scan when i = 2;
    top.total := top.total + i;
    declare
      total int := 1;
    begin
      exit scan when top.total > total;
    end;
  end loop scan;
  <<scan>>
  loop
    exit scan;
  end loop;
  return total;
end top $$;
",
    );
    assert_eq!(file.definition(file.at("scan when", 0)), [(5, "scan")]);
    assert_eq!(file.definition(file.at("scan;", 0)), [(5, "scan")]);
    assert_eq!(file.definition(file.at("scan;", 1)), [(15, "scan")]);
    assert_eq!(file.definition(file.at("top.total :=", 0)), [(1, "top")]);
    assert_eq!(file.definition(file.at("top.total +", 0)), [(1, "top")]);
    assert_eq!(file.definition(file.at("top $$", 0)), [(1, "top")]);
    // The variable that the label qualifies, past the shadowing one of the inner block.
    assert_eq!(
        file.definition(file.at("top.total >", 0) + TextSize::from(4)),
        [(3, "total")]
    );
    assert_eq!(
        file.references(file.at("scan", 0), true),
        [(5, "scan"), (7, "scan"), (12, "scan"), (14, "scan")]
    );
    assert_eq!(file.references(file.at("scan", 4), false), [(17, "scan")]);
    assert_eq!(
        file.references(file.at("top", 0), true),
        [(1, "top"), (8, "top"), (8, "top"), (12, "top"), (20, "top")]
    );
}

/// A name that is a column, not a variable, has no definition or references.
#[pgls_test_utils::db_test]
async fn columns_in_plpgsql_functions_have_no_definition(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create table items (id int, price int);
create function f(n int) returns int language plpgsql as $$
declare
  total int;
begin
  select sum(price) into total from items where id = n;
  return total;
end $$;
",
    );
    assert!(file.definition(file.at("price)", 0)).is_empty());
    assert!(file.definition(file.at("id =", 0)).is_empty());
    assert!(file.references(file.at("id =", 0), true).is_empty());
    // Keywords aren't variables either. The function's name is the label of its own block.
    assert_eq!(file.definition(file.at("f(", 0)), [(1, "f")]);
    assert!(file.definition(file.at("return", 0)).is_empty());
    // The parameter in the same statement is.
    assert_eq!(file.definition(file.at("n;", 0)), [(1, "n")]);
}

/// In `'...'` and `E'...'` bodies, whose text isn't the source text, the variables and
/// parameters are at their place in the file, also after escaped quotes: definition, references,
/// hover and semantic tokens.
#[pgls_test_utils::db_test]
async fn plpgsql_names_in_bodies_with_escaped_quotes(test_db: PgPool) {
    let file = NavigationFile::open(
        &test_db,
        "create function quoted_totals(customer int) returns text language plpgsql as '
declare
  label text := ''a''; total int := length(''a'');
begin
  total := length(''b'') + customer;
  execute ''select '''''' || label || '''''''' into label;
  return ''x'' || total || ''y'' || label;
end';
create function escaped_totals(customer int) returns text language plpgsql as E'
declare
  label text := \\'a\\'; total int := length(\\'a\\');
begin
  total := length(\\'b\\') + customer;
  execute \\'select \\'\\'\\' || label || \\'\\'\\'\\' into label;
  return \\'x\\' || total || \\'y\\' || label;
end';
",
    );
    let hover = |position: TextSize| {
        let blocks = file
            .workspace
            .on_hover(OnHoverParams {
                project_key: file.project_key,
                path: file.path.clone(),
                position,
                generation: None,
            })
            .expect("Unable to hover")
            .markdown_blocks;
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        blocks.into_iter().next().unwrap()
    };
    for (n, line) in [(0, 0), (1, 8)] {
        let total = file.at("total ||", n);
        assert_eq!(file.definition(total), [(line + 2, "total")]);
        assert_eq!(
            file.definition(file.at("customer;", n)),
            [(line, "customer")]
        );
        assert_eq!(
            file.references(total, true),
            [
                (line + 2, "total"),
                (line + 4, "total"),
                (line + 6, "total")
            ]
        );
        assert_eq!(
            file.references(file.at("label ||", n), false),
            [
                (line + 5, "label"),
                (line + 5, "label"),
                (line + 6, "label")
            ]
        );
        // A use, the declaration and the target of an assignment.
        for position in [total, file.at("total int", n), file.at("total :=", n)] {
            let block = hover(position);
            assert!(block.contains("`total`"), "{block}");
            assert!(block.contains("int - variable"), "{block}");
        }
        let block = hover(file.at("label;", n));
        assert!(block.contains("text - variable"), "{block}");
    }

    let tokens = file
        .workspace
        .pull_semantic_tokens(PullSemanticTokensParams {
            project_key: file.project_key,
            path: file.path.clone(),
            range: None,
            generation: None,
        })
        .expect("Unable to pull semantic tokens")
        .tokens;
    for pair in tokens.windows(2) {
        assert!(
            pair[0].range.end() <= pair[1].range.start(),
            "overlapping tokens: {pair:?}"
        );
    }
    let names = file.texts(
        tokens
            .iter()
            .filter(|token| {
                matches!(
                    token.kind,
                    SemanticTokenKind::Variable | SemanticTokenKind::Parameter
                )
            })
            .map(|token| token.range),
    );
    let expected = |line: usize| {
        [
            (line, "customer"),
            (line + 2, "label"),
            (line + 2, "total"),
            (line + 4, "total"),
            (line + 4, "customer"),
            (line + 5, "label"),
            (line + 5, "label"),
            (line + 6, "total"),
            (line + 6, "label"),
        ]
    };
    assert_eq!(names, [expected(0), expected(8)].concat());
}

/// Without a connection, the catalog of `db.schemaFile` serves the type checks and hover, with
/// the DDL of the file applied on top. A schema file that can't be read, or that was exported
/// before 0.27, fails the configuration, which keeps the settings it had.
#[pgls_test_utils::db_test]
async fn the_schema_file_serves_requests_without_a_database(test_db: PgPool) {
    test_db
        .execute("create table schema_file_items (id int, name text);")
        .await
        .expect("Failed to setup test database");
    let snapshot = pgls_catalog::Snapshot::load(&test_db).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(
        folder.path().join("schema.json"),
        serde_json::to_string(&snapshot).unwrap(),
    )
    .unwrap();
    std::fs::write(folder.path().join("old.json"), r#"{ "schemas": [] }"#).unwrap();

    let workspace = WorkspaceServer::new();
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: Some(folder.path().to_path_buf()),
            real_path: None,
        })
        .unwrap();
    let configure = |schema_file: &str| {
        workspace.update_settings(UpdateSettingsParams {
            project_key,
            configuration: PartialConfiguration {
                db: Some(PartialDatabaseConfiguration {
                    disable_connection: Some(true),
                    schema_file: Some(schema_file.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: Some(folder.path().to_path_buf()),
            replace: true,
        })
    };
    configure("schema.json").unwrap();

    let path = PgLSPath::new(folder.path().join("a.sql"));
    let content = "create table schema_file_orders (id int);\n\
        select nmae from schema_file_items;\n\
        select id from schema_file_orders;\n\
        select length(1);\n";
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: content.into(),
            version: 1,
        })
        .unwrap();
    // The type checks, with `schema_file_orders` from the file.
    let typecheck_categories = || {
        let mut categories: Vec<String> = workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .unwrap()
            .diagnostics
            .iter()
            .filter_map(|diagnostic| diagnostic.category())
            .map(|category| category.name().to_string())
            .filter(|name| {
                name.starts_with("lint/unknown") || name == "lint/functionArgumentMismatch"
            })
            .collect();
        categories.sort();
        categories
    };
    let expected = ["lint/functionArgumentMismatch", "lint/unknownColumn"];
    assert_eq!(typecheck_categories(), expected);

    let offset = content.find("schema_file_items;").unwrap() + 2;
    let blocks = workspace
        .on_hover(OnHoverParams {
            generation: None,
            project_key,
            path: path.clone(),
            position: u32::try_from(offset).unwrap().into(),
        })
        .unwrap()
        .markdown_blocks;
    assert!(
        blocks.iter().any(|block| block.contains("- name: text")),
        "{blocks:?}"
    );

    for (schema_file, reason) in [
        ("missing.json", "os error 2"),
        ("old.json", "exported by a version before 0.27"),
    ] {
        let error = configure(schema_file).unwrap_err().to_string();
        assert!(error.contains("`db.schemaFile`"), "{error}");
        assert!(error.contains(reason), "{error}");
        assert_eq!(typecheck_categories(), expected);
    }
}

/// Two projects that each have their own `db.schemaFile`, with one open document each.
struct TwoSchemaFiles {
    workspace: WorkspaceServer,
    folder: tempfile::TempDir,
    projects: [(ProjectKey, PgLSPath); 2],
}

impl TwoSchemaFiles {
    fn new() -> Self {
        let workspace = WorkspaceServer::new();
        let folder = tempfile::tempdir().unwrap();
        let projects = ["a", "b"].map(|name| {
            let root = folder.path().join(name);
            std::fs::create_dir(&root).unwrap();
            let snapshot = pgls_catalog::Snapshot {
                typing_metadata: true,
                ..Default::default()
            };
            std::fs::write(
                root.join("schema.json"),
                serde_json::to_string(&snapshot).unwrap(),
            )
            .unwrap();
            let project_key = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: Some(root.clone()),
                    real_path: None,
                })
                .unwrap();
            (project_key, PgLSPath::new(root.join("test.sql")))
        });
        let this = Self {
            workspace,
            folder,
            projects,
        };
        for (index, (project_key, path)) in this.projects.iter().enumerate() {
            this.configure(index);
            this.workspace
                .open_file(OpenFileParams {
                    project_key: *project_key,
                    path: path.clone(),
                    content: "select 1;\nselect 2;\n".into(),
                    version: 1,
                })
                .unwrap();
        }
        this
    }

    /// Applies the configuration of the project at `index`, which loads its schema file again.
    fn configure(&self, index: usize) {
        self.workspace
            .update_settings(UpdateSettingsParams {
                project_key: self.projects[index].0,
                configuration: PartialConfiguration {
                    db: Some(PartialDatabaseConfiguration {
                        disable_connection: Some(true),
                        schema_file: Some("schema.json".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: Some(self.folder.path().join(["a", "b"][index])),
                replace: true,
            })
            .unwrap();
    }

    /// Pulls the diagnostics of the document at `index`. Returns how many statements that
    /// analysed.
    fn pull(&self, index: usize) -> usize {
        let analysed = || {
            self.workspace
                .analysed_statements
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let before = analysed();
        let (project_key, path) = &self.projects[index];
        self.workspace
            .pull_file_diagnostics(crate::workspace::PullFileDiagnosticsParams {
                project_key: *project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: 100,
                only: vec![],
                skip: vec![],
            })
            .unwrap();
        analysed() - before
    }

    /// The bases that the workspace keeps, the most recently used last.
    fn bases(&self) -> Vec<Arc<pgls_catalog::CatalogBase>> {
        self.workspace.catalog_bases.lock().clone()
    }
}

/// Requests that alternate between two schema files index each once, so the analyses of their
/// documents, which are cached for the index, stay cached.
#[test]
fn alternating_between_schema_files_keeps_the_bases_and_analyses() {
    let files = TwoSchemaFiles::new();
    assert_eq!((files.pull(0), files.pull(1)), (2, 2));
    let bases = files.bases();
    assert_eq!(bases.len(), 2);

    for _ in 0..3 {
        assert_eq!((files.pull(0), files.pull(1)), (0, 0));
        // The same bases, not ones built again.
        let after = files.bases();
        assert_eq!(after.len(), 2);
        assert!(
            bases
                .iter()
                .zip(&after)
                .all(|(before, after)| Arc::ptr_eq(before, after))
        );
    }
}

/// The base of a snapshot that was replaced is freed by the next request that needs a base, also
/// one for another schema file whose base is kept.
#[test]
fn the_base_of_a_replaced_snapshot_is_freed() {
    let files = TwoSchemaFiles::new();
    files.pull(0);
    files.pull(1);
    let [replaced, kept] = files
        .bases()
        .iter()
        .map(Arc::downgrade)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();

    files.configure(0);
    // A request for the other schema file, whose base is kept.
    files.pull(1);
    let bases = files.bases();
    assert_eq!(bases.len(), 1);
    assert!(Arc::ptr_eq(&bases[0], &kept.upgrade().unwrap()));

    // The cache of the first document held the replaced base until its next request.
    files.pull(0);
    super::document_cache::StaleEntries::join_drop_threads();
    assert!(replaced.upgrade().is_none());
    assert_eq!(files.bases().len(), 2);
}

/// One database more than the workspace keeps bases for evicts the one used least recently.
#[test]
fn a_database_past_the_limit_evicts_the_least_recently_used_base() {
    let workspace = WorkspaceServer::new();
    let snapshots: Vec<_> = (0..=super::walk::CATALOG_BASES_MAX)
        .map(|_| Arc::new(pgls_catalog::Snapshot::default()))
        .collect();
    let (past_limit, kept) = snapshots.split_last().unwrap();
    let bases: Vec<_> = kept
        .iter()
        .map(|snapshot| workspace.catalog_base(snapshot))
        .collect();
    // The first one is used again, so the second one is the least recently used.
    assert!(Arc::ptr_eq(&workspace.catalog_base(&kept[0]), &bases[0]));

    workspace.catalog_base(past_limit);
    let is_kept = |snapshot| {
        workspace
            .catalog_bases
            .lock()
            .iter()
            .any(|base| base.is_built_from(snapshot))
    };
    // All but the second one.
    let expected: Vec<_> = (0..snapshots.len()).map(|index| index != 1).collect();
    assert_eq!(snapshots.iter().map(is_kept).collect::<Vec<_>>(), expected);
    assert!(!Arc::ptr_eq(&workspace.catalog_base(&kept[1]), &bases[1]));
}
