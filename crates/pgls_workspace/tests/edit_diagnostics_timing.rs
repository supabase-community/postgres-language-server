//! How long the diagnostics of a file take after a keystroke, with the database, at the end, in
//! the middle and at the start of files of several sizes. Not a test: run it with
//!
//! ```sh
//! cargo test -p pgls_workspace --release --test edit_diagnostics_timing -- --ignored --nocapture
//! ```
//!
//! `PGLS_TIMING_LINES` sets the sizes, e.g. `1000,70000`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "a timing run, not a test of the code"
)]

use std::time::{Duration, Instant};

use pgls_analyse::RuleCategories;
use pgls_configuration::{Merge, PartialConfiguration, database::PartialDatabaseConfiguration};
use pgls_fs::PgLSPath;
use pgls_workspace::{
    Workspace,
    features::{diagnostics::PullFileDiagnosticsParams, on_hover::OnHoverParams},
    workspace::{
        ChangeFileParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
        UpdateSettingsParams, server::WorkspaceServer,
    },
};
use sqlx::PgPool;

/// Keystrokes per position after the first one, whose median is reported.
const KEYSTROKES: usize = 5;

/// A group of statements that create, change and use a table, about 16 lines.
fn group(i: usize) -> String {
    format!(
        "create table t{i} (id bigint primary key, name text not null, status text, created_at timestamptz default now());\n\
         alter table t{i} add column note text;\n\
         create index t{i}_name_idx on t{i} (name);\n\
         create view v{i} as select id, name, note from t{i} where status = 'active';\n\
         create function f{i}(a bigint) returns bigint language plpgsql as $$\n\
         declare\n  r bigint;\n\
         begin\n  select count(*) into r from t{i} where id = a;\n  return r;\nend $$;\n\
         insert into t{i} (id, name) values (1, 'x');\n\
         update t{i} set note = 'y' where id = 1;\n\
         select v.id, v.name, f{i}(v.id) from v{i} v order by v.name;\n\
         -- {i}\n\n"
    )
}

fn file(lines: usize) -> String {
    let mut sql = String::new();
    let mut i = 0;
    while sql.lines().count() < lines {
        sql.push_str(&group(i));
        i += 1;
    }
    sql
}

struct Timing {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    path: PgLSPath,
    content: String,
    version: i32,
}

impl Timing {
    fn open(database: &str, content: String) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        let mut configuration = PartialConfiguration::init();
        configuration.merge_with(
            serde_json::from_str(&format!(r#"{{ "files": {{ "maxSize": {} }} }}"#, u64::MAX))
                .unwrap(),
        );
        configuration.merge_with(PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                database: Some(database.to_string()),
                ..Default::default()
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
        let path = PgLSPath::new("timing.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: content.clone(),
                version: 1,
            })
            .unwrap();
        let timing = Self {
            workspace,
            project_key,
            path,
            content,
            version: 1,
        };
        timing.pull();
        timing
    }

    fn pull(&self) -> usize {
        self.workspace
            .pull_file_diagnostics(PullFileDiagnosticsParams {
                project_key: self.project_key,
                path: self.path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: vec![],
                skip: vec![],
            })
            .unwrap()
            .diagnostics
            .len()
    }

    /// Hovers on the column `note` of the `update` at or after `offset`, the statement that the
    /// keystrokes edit, and returns how many hover results there were.
    fn hover(&self, offset: usize) -> usize {
        let at = offset + self.content[offset..].find("set note").unwrap() + "set ".len();
        self.workspace
            .on_hover(OnHoverParams {
                project_key: self.project_key,
                path: self.path.clone(),
                position: u32::try_from(at).unwrap().into(),
                generation: None,
            })
            .unwrap()
            .into_iter()
            .count()
    }

    /// Types a character into the string literal `'y'` of the `update` at or after `offset`,
    /// and returns how long the diagnostics took after it, and then hover after them.
    fn keystroke(&mut self, offset: usize) -> (Duration, Duration) {
        let at = offset + self.content[offset..].find("note = 'y").unwrap() + "note = 'y".len();
        self.content.insert(at, 'y');
        self.version += 1;
        self.workspace
            .change_file(ChangeFileParams {
                project_key: self.project_key,
                path: self.path.clone(),
                version: self.version,
                content: self.content.clone(),
            })
            .unwrap();
        let start = Instant::now();
        self.pull();
        let diagnostics = start.elapsed();
        let start = Instant::now();
        assert!(self.hover(offset) > 0, "hover shows the column");
        (diagnostics, start.elapsed())
    }
}

#[pgls_test_utils::db_test]
#[ignore = "a timing run, see the module documentation"]
async fn edit_diagnostics_timing(test_db: PgPool) {
    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let sizes: Vec<usize> = std::env::var("PGLS_TIMING_LINES")
        .unwrap_or_else(|_| "1000,4000,17600,70000".into())
        .split(',')
        .map(|lines| lines.trim().parse().unwrap())
        .collect();
    tokio::task::spawn_blocking(move || {
        for lines in sizes {
            let content = file(lines);
            for (name, fraction) in [("end", 0.97), ("middle", 0.5), ("start", 0.02)] {
                let mut timing = Timing::open(&database, content.clone());
                let offset = (content.len() as f64 * fraction) as usize;
                let offset = content[..offset].rfind('\n').map_or(0, |line| line + 1);
                let (first, _) = timing.keystroke(offset);
                let (mut rest, mut hovers): (Vec<Duration>, Vec<Duration>) =
                    (0..KEYSTROKES).map(|_| timing.keystroke(offset)).unzip();
                rest.sort_unstable();
                hovers.sort_unstable();
                eprintln!(
                    "{lines:>6} lines, {name:<6}: first keystroke {:>7.1} ms, next ones (median) {:>7.1} ms, hover after them (median) {:>6.1} ms",
                    first.as_secs_f64() * 1e3,
                    rest[KEYSTROKES / 2].as_secs_f64() * 1e3,
                    hovers[KEYSTROKES / 2].as_secs_f64() * 1e3,
                );
            }
        }
    })
    .await
    .unwrap();
}
