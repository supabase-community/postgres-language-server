//! Checks that formatting a file and the work of the language server after an edit take time
//! linear in the number of statements of the file, without a database. [`LinearTime`] says how.
//! `scale.rs` counts the allocations of the same requests, which a loop that doesn't allocate
//! doesn't change.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::time::Duration;

use pgls_analyse::RuleCategories;
use pgls_configuration::PartialConfiguration;
use pgls_fs::PgLSPath;
use pgls_templating::Template;
use pgls_test_utils::scaling::{CpuTime, LinearTime};
use pgls_workspace::{
    Workspace,
    features::{diagnostics::PullFileDiagnosticsParams, semantic_tokens::PullSemanticTokensParams},
    testing::TemplateFormat,
    workspace::{
        ChangeFileParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
        UpdateSettingsParams, server::WorkspaceServer,
    },
};

/// Statements that formatting changes, repeated for a larger file.
const STATEMENTS: &str = "create table t (id bigint primary key, name text not null, created_at timestamp default now());\n\
     select   t.id, t.name from t where t.id = 1 and t.name <> 'a' order by t.created_at;\n\
     update t set name = 'b'   where id = 2;\n";

/// How long a request on the smaller file takes at least: with less, the file has so few
/// statements that the cost of each one hides a part that grows with their square.
const CALIBRATED_TIME_MIN: Duration = Duration::from_millis(30);

#[test]
fn formatting_a_file_takes_linear_time() {
    let workloads = [
        (Template::None, STATEMENTS),
        (
            Template::None,
            "select   * from t where id = :id and name = :'name' and note = @note;\n",
        ),
        (
            Template::GoPrintf,
            "select   * from %s.users where id = %d and note = %q;\n",
        ),
        (
            Template::RustFmt,
            "select   {} , {name} from {schema}.t where n = {0:>4};\n",
        ),
    ];
    for (template, unit) in workloads {
        let format = TemplateFormat::new(template);
        let first_line = unit.lines().next().unwrap_or_default();
        LinearTime::new(
            format!("formatting {template:?} `{first_line}`"),
            |repeats| unit.repeat(repeats),
            |sql| {
                let start = CpuTime::now();
                let formatted = format.format(sql, None);
                let elapsed = start.elapsed();
                assert_ne!(&formatted, sql, "the file wasn't formatted");
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .assert();
    }
}

#[test]
fn an_edit_takes_linear_time() {
    // Each run opens the file again, since a second edit to the same content would find the
    // work of the first one done.
    LinearTime::new(
        "an edit, its diagnostics and semantic tokens",
        |repeats| STATEMENTS.repeat(repeats),
        |content| {
            let file = EditedFile::open(content);
            let start = CpuTime::now();
            file.type_space_in_the_middle();
            start.elapsed()
        },
    )
    .calibrated_to(CALIBRATED_TIME_MIN)
    .assert();
}

/// A file open in a workspace without a database, whose diagnostics were pulled.
struct EditedFile {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    path: PgLSPath,
    content: String,
}

impl EditedFile {
    fn open(content: &str) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        // Files of any size, for the nightly run's large inputs.
        let configuration: PartialConfiguration = serde_json::from_str(&format!(
            r#"{{ "db": {{ "disableConnection": true }}, "files": {{ "maxSize": {} }} }}"#,
            u64::MAX
        ))
        .unwrap();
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
        let file = Self {
            workspace,
            project_key,
            path: PgLSPath::new("edited.sql"),
            content: content.to_string(),
        };
        file.workspace
            .open_file(OpenFileParams {
                project_key,
                path: file.path.clone(),
                content: file.content.clone(),
                version: 1,
            })
            .unwrap();
        file.pull_diagnostics();
        file
    }

    /// What the language server does on a keystroke: the change, the diagnostics without the
    /// database and the semantic tokens of the file.
    fn type_space_in_the_middle(&self) {
        let middle = self.content[..self.content.len() / 2]
            .rfind('\n')
            .map_or(0, |line| line + 1);
        self.workspace
            .change_file(ChangeFileParams {
                project_key: self.project_key,
                path: self.path.clone(),
                version: 2,
                content: format!("{} {}", &self.content[..middle], &self.content[middle..]),
            })
            .unwrap();
        self.pull_diagnostics();
        self.workspace
            .pull_semantic_tokens(PullSemanticTokensParams {
                generation: None,
                project_key: self.project_key,
                path: self.path.clone(),
                range: None,
            })
            .unwrap();
    }

    fn pull_diagnostics(&self) {
        self.workspace
            .pull_file_diagnostics(PullFileDiagnosticsParams {
                project_key: self.project_key,
                path: self.path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: vec![],
                skip: vec![],
            })
            .unwrap();
    }
}
