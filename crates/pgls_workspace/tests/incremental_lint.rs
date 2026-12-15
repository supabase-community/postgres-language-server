//! The analysis after an edit resumes where the edit is and keeps the diagnostics of the
//! statements before it. Random editing sessions check that the diagnostics after each edit are
//! those of a document opened on the same text: statements that change the catalog and the
//! session, statements whose rules look at the statements after them (triggers, transactions,
//! functions called before they are created), statements that don't parse, placeholder names and
//! migration sections, typed and deleted character by character or statement by statement.
//!
//! Hover and inlay hints, whose walk resumes from the checkpoints that the editor requests leave,
//! are checked the same way in one session in [`EDITOR_SESSIONS_EVERY`].
//!
//! The caches key their entries by offsets, so edits at the start of the file and edits that move
//! the migration markers are more likely than the others: a statement and a section can start
//! at zero, and a marker put before a statement changes the state before it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::path::Path;

use pgls_analyse::RuleCategories;
use pgls_configuration::{
    PartialConfiguration, database::PartialDatabaseConfiguration,
    migrations::PartialMigrationsConfiguration,
};
use pgls_fs::PgLSPath;
use pgls_migrations::MigrationTool;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::{
    Workspace,
    features::{
        diagnostics::PullFileDiagnosticsParams, inlay_hints::PullInlayHintsParams,
        on_hover::OnHoverParams,
    },
    workspace::{
        ChangeFileParams, CloseFileParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
        UpdateSettingsParams, server::WorkspaceServer,
    },
};
use proptest::{prelude::*, test_runner::TestRunner};
use sqlx::{Executor, PgPool};

/// The number of sessions, without `PROPTEST_CASES`.
const SESSIONS_DEFAULT: u32 = 192;

/// Hover and inlay hints are requested at every line after every edit, which costs about 14
/// times the diagnostics, so one session in this many checks them. The others check more
/// sessions of diagnostics in the same time.
const EDITOR_SESSIONS_EVERY: u32 = 4;

/// The statements a session puts together. They create, change and drop the same few objects,
/// so that an edit of one changes what the later ones see.
const STATEMENTS: &[&str] = &[
    "create table a (id int primary key, name text);",
    "create table b (id int, a_id int references a (id));",
    "create table c (id int);",
    "alter table a add column note text;",
    "alter table a drop column name;",
    "alter table a alter column id type bigint;",
    "alter table a rename to a2;",
    "drop table a;",
    "drop table b;",
    "create view v as select id, name from a;",
    "select name, note from a;",
    "select nope from a;",
    "select * from v;",
    "select * from items where id = 1;",
    "insert into a (id, name) values (1, 'x');",
    "update b set a_id = 2 where id = 1;",
    "delete from items;",
    "create index concurrently a_name_idx on a (name);",
    "create index a_id_idx on a (id);",
    "begin;",
    "commit;",
    "rollback;",
    "savepoint s;",
    "create function f(x int) returns int language sql as $$ select x + 1 $$;",
    "select f(1), f('a');",
    "alter function f(int) rename to f2;",
    "select f2(1);",
    "create function g() returns int language plpgsql as $$\ndeclare r int;\nbegin\n  select count(*) into r from c;\n  return r;\nend $$;",
    "create function h() returns void language plpgsql as $$\nbegin\n  create table e (id int);\n  insert into e values (1);\nend $$;",
    "select g(), h();",
    "create function trg() returns trigger language plpgsql as $$\nbegin\n  new.name := upper(new.nope);\n  return new;\nend $$;",
    "create trigger a_trg before insert on a for each row execute function trg();",
    "create trigger b_trg before insert on b for each row execute function trg();",
    "drop trigger a_trg on a;",
    "do $$ begin create table d (id int); end $$;",
    "do $$ begin perform 1; end $$;",
    "select * from d;",
    "alter table :tbl add column x int;",
    "select * from a where id = :id;",
    "selec 1;",
    "create table (;",
    "create type mood as enum ('happy');",
    "alter type mood add value 'sad';",
    "select 'happy'::mood, 'angry'::mood;",
    "create schema other;",
    "set search_path to other, public;",
    "create table other.a (id int, other_name text);",
    "drop schema other cascade;",
    "vacuum a;",
    "lock table a;",
    "truncate a;",
    "-- a comment",
    "-- pgls-ignore banDropTable",
    "-- migrate:up",
    "-- migrate:down",
];

/// Characters that typing inserts: they start and end statements, strings and dollar quotes.
const TYPED: &[char] = &[' ', ';', 'a', '(', ')', '\'', '$', '\n', ':', '-', 'x'];

#[derive(Debug, Clone)]
enum Edit {
    /// Inserts the statement of [`STATEMENTS`] before the statement at the index, modulo the
    /// number of statements plus one.
    InsertStatement(usize, usize),
    /// Removes the line at the index, modulo the number of lines.
    RemoveLine(usize),
    /// Replaces the line at the index with a statement of [`STATEMENTS`].
    ReplaceLine(usize, usize),
    /// Types a character of [`TYPED`] at the offset, modulo the length of the text plus one.
    Type(usize, usize),
    /// Deletes up to the number of characters at the offset.
    Delete(usize, usize),
    /// Types a character of [`TYPED`] where the last edit changed the text, like a second
    /// keystroke, whose walk resumes from the checkpoint the first one left.
    TypeAgain(usize),
}

/// An index of [`STATEMENTS`]: one in five is a migration marker, the last two.
fn statement() -> impl Strategy<Value = usize> + Clone {
    prop_oneof![
        1 => (STATEMENTS.len() - 2)..STATEMENTS.len(),
        4 => 0..STATEMENTS.len(),
    ]
}

/// Where an edit is, modulo the number of lines or the length of the text: one in four is at
/// the start of the file.
fn at() -> impl Strategy<Value = usize> {
    prop_oneof![1 => Just(0), 3 => any::<usize>()]
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        (at(), statement()).prop_map(|(at, s)| Edit::InsertStatement(at, s)),
        at().prop_map(Edit::RemoveLine),
        (at(), statement()).prop_map(|(at, s)| Edit::ReplaceLine(at, s)),
        (at(), 0..TYPED.len()).prop_map(|(at, c)| Edit::Type(at, c)),
        (at(), 1..12usize).prop_map(|(at, n)| Edit::Delete(at, n)),
        (0..TYPED.len()).prop_map(Edit::TypeAgain),
    ]
}

impl Edit {
    /// The text after the edit. `last` is where the last edit changed the text. The statements
    /// are ASCII, so every offset is a char boundary.
    fn apply(&self, text: &str, last: usize) -> String {
        let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
        match *self {
            Edit::InsertStatement(at, statement) => {
                let at = at % (lines.len() + 1);
                let line = format!("{}\n", STATEMENTS[statement]);
                lines.insert(at, &line);
                lines.concat()
            }
            Edit::RemoveLine(at) if !lines.is_empty() => {
                lines.remove(at % lines.len());
                lines.concat()
            }
            Edit::ReplaceLine(at, statement) if !lines.is_empty() => {
                let line = format!("{}\n", STATEMENTS[statement]);
                let at = at % lines.len();
                lines[at] = &line;
                lines.concat()
            }
            Edit::Type(at, c) => {
                let mut text = text.to_string();
                text.insert(at % (text.len() + 1), TYPED[c]);
                text
            }
            Edit::TypeAgain(c) => {
                let mut text = text.to_string();
                text.insert(last.min(text.len()), TYPED[c]);
                text
            }
            Edit::Delete(at, n) if !text.is_empty() => {
                let at = at % text.len();
                let end = (at + n).min(text.len());
                format!("{}{}", &text[..at], &text[end..])
            }
            Edit::RemoveLine(_) | Edit::ReplaceLine(..) | Edit::Delete(..) => text.to_string(),
        }
    }
}

/// A workspace whose catalog is that of the test database, from a schema file, so that the
/// typecheck rules run without database calls.
struct Session {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    edited: PgLSPath,
    fresh: PgLSPath,
}

impl Session {
    fn new(folder: &Path, tool: Option<MigrationTool>) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(folder.to_path_buf()),
                real_path: None,
            })
            .unwrap();
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration: PartialConfiguration {
                    db: Some(PartialDatabaseConfiguration {
                        disable_connection: Some(true),
                        schema_file: Some("schema.json".into()),
                        ..Default::default()
                    }),
                    migrations: tool.map(|tool| PartialMigrationsConfiguration {
                        tool: Some(tool),
                        // The down sections aren't analysed.
                        lint_down: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: Some(folder.to_path_buf()),
                replace: true,
            })
            .unwrap();
        let path = |name: &str| PgLSPath::new(folder.join(name));
        Self {
            workspace,
            project_key,
            edited: path("20250301120000_edited.sql"),
            fresh: path("20250301120000_fresh.sql"),
        }
    }

    fn pull(&self, path: &PgLSPath) -> Vec<String> {
        let result = self
            .workspace
            .pull_file_diagnostics(PullFileDiagnosticsParams {
                project_key: self.project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: vec![],
                skip: vec![],
            })
            .unwrap();
        assert!(!result.stopped);
        // The same for both documents, whose paths differ.
        result
            .diagnostics
            .iter()
            .map(|diagnostic| format!("{diagnostic:?}").replace("_fresh.sql", "_edited.sql"))
            .collect()
    }

    /// The diagnostics, and with `editor` the hover and inlay hints of the document at `path`
    /// whose text is `text`. Hover is requested where the last edit changed the text, `edited`,
    /// like after a keystroke, then at two offsets of each line from the top, with the inlay
    /// hints of each line after it, like an editor scrolling through the file.
    fn features(
        &self,
        path: &PgLSPath,
        text: &str,
        edited: usize,
        editor: bool,
    ) -> (Vec<String>, Vec<String>) {
        let diagnostics = self.pull(path);
        if !editor {
            return (diagnostics, Vec::new());
        }
        let hover = |at: usize| {
            let hover = self
                .workspace
                .on_hover(OnHoverParams {
                    project_key: self.project_key,
                    path: path.clone(),
                    position: TextSize::try_from(at).unwrap(),
                    generation: None,
                })
                .unwrap();
            let blocks: Vec<String> = hover.into_iter().collect();
            format!("hover {at}: {blocks:?}")
        };
        let mut features = vec![hover(edited.min(text.len()))];
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            for at in [start + line.len() / 3, start + line.len() * 2 / 3] {
                features.push(hover(at));
            }
            let end = start + line.len();
            let hints = self
                .workspace
                .pull_inlay_hints(PullInlayHintsParams {
                    project_key: self.project_key,
                    path: path.clone(),
                    range: TextRange::new(
                        TextSize::try_from(start).unwrap(),
                        TextSize::try_from(end).unwrap(),
                    ),
                    generation: None,
                })
                .unwrap();
            features.push(format!("hints {start}..{end}: {:?}", hints.hints));
            start = end;
        }
        (diagnostics, features)
    }

    /// The diagnostics, hover and inlay hints of a document opened on `text`, see
    /// [`Self::features`].
    fn fresh(&self, text: &str, edited: usize, editor: bool) -> (Vec<String>, Vec<String>) {
        self.workspace
            .open_file(OpenFileParams {
                project_key: self.project_key,
                path: self.fresh.clone(),
                content: text.to_string(),
                version: 1,
            })
            .unwrap();
        let features = self.features(&self.fresh, text, edited, editor);
        self.workspace
            .close_file(CloseFileParams {
                project_key: self.project_key,
                path: self.fresh.clone(),
            })
            .unwrap();
        features
    }

    /// The text of the statements of [`STATEMENTS`] at the indices, one per line.
    fn text(statements: &[usize]) -> String {
        statements
            .iter()
            .map(|statement| format!("{}\n", STATEMENTS[*statement]))
            .collect()
    }

    /// Opens `text`, applies `edits` one by one and checks the diagnostics after each, and with
    /// `editor` the hover and inlay hints, see [`Self::features`].
    fn run(&self, text: String, edits: &[Edit], editor: bool) -> Result<(), TestCaseError> {
        self.workspace
            .open_file(OpenFileParams {
                project_key: self.project_key,
                path: self.edited.clone(),
                content: text.clone(),
                version: 1,
            })
            .unwrap();
        let mut text = text;
        let mut result = Ok(());
        prop_assert_eq!(
            self.features(&self.edited, &text, 0, editor),
            self.fresh(&text, 0, editor)
        );
        // Where the last edit changed the text.
        let mut last = 0;
        for (version, edit) in (2..).zip(edits) {
            let edited_text = edit.apply(&text, last);
            last = text
                .bytes()
                .zip(edited_text.bytes())
                .take_while(|(before, after)| before == after)
                .count();
            text = edited_text;
            self.workspace
                .change_file(ChangeFileParams {
                    project_key: self.project_key,
                    path: self.edited.clone(),
                    version,
                    content: text.clone(),
                })
                .unwrap();
            let edited = self.features(&self.edited, &text, last, editor);
            let fresh = self.fresh(&text, last, editor);
            if edited != fresh {
                result = Err(TestCaseError::fail(format!(
                    "after {edit:?} the diagnostics, hover or inlay hints of\n{text}\ndiffer from a fresh document's:\nedited: {edited:#?}\nfresh: {fresh:#?}"
                )));
                break;
            }
        }
        self.workspace
            .close_file(CloseFileParams {
                project_key: self.project_key,
                path: self.edited.clone(),
            })
            .unwrap();
        result
    }
}

fn sessions(folder: &Path, tool: Option<MigrationTool>) {
    let session = Session::new(folder, tool);
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(SESSIONS_DEFAULT);
    let mut runner = TestRunner::new(ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    // Part of the input, so that shrinking a failure keeps checking what failed.
    let editor = prop::bool::weighted(1.0 / f64::from(EDITOR_SESSIONS_EVERY));
    let strategy = (
        prop::collection::vec(statement(), 1..24),
        prop::collection::vec(edit(), 1..12),
        editor,
    );
    runner
        .run(&strategy, |(statements, edits, editor)| {
            session.run(Session::text(&statements), &edits, editor)
        })
        .unwrap();
}

/// A folder with `schema.json`, the snapshot of the test database with a table `items`.
async fn schema_folder(test_db: &PgPool) -> tempfile::TempDir {
    test_db
        .execute("create table items (id int, name text);")
        .await
        .unwrap();
    let snapshot = pgls_catalog::Snapshot::load(test_db).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(
        folder.path().join("schema.json"),
        serde_json::to_string(&snapshot).unwrap(),
    )
    .unwrap();
    folder
}

#[pgls_test_utils::db_test]
async fn diagnostics_after_edits_are_those_of_a_fresh_document(test_db: PgPool) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || sessions(folder.path(), None))
        .await
        .unwrap();
}

#[pgls_test_utils::db_test]
async fn diagnostics_after_edits_of_a_migration_are_those_of_a_fresh_document(test_db: PgPool) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || sessions(folder.path(), Some(MigrationTool::Dbmate)))
        .await
        .unwrap();
}

/// A session that the property test found: the edit at the end resumed the analysis after the
/// `VACUUM` of a dbmate section that runs in a transaction, and its diagnostic was lost.
#[pgls_test_utils::db_test]
async fn a_statement_in_a_migration_transaction_keeps_its_diagnostic_after_an_edit_below(
    test_db: PgPool,
) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || {
        let session = Session::new(folder.path(), Some(MigrationTool::Dbmate));
        let text = Session::text(&[29, 53, 5, 31, 3, 1, 14, 11, 28, 0, 48, 2, 0, 0, 0]);
        let edits = [
            Edit::TypeAgain(2),
            Edit::InsertStatement(1059794735330723042, 1),
            Edit::InsertStatement(11283746046819640534, 10),
            Edit::RemoveLine(15704479005308964948),
            Edit::InsertStatement(4658411314561918178, 35),
        ];
        session.run(text, &edits, true).unwrap();
    })
    .await
    .unwrap();
}

/// A session that the property test found: a marker line in the body of a function whose
/// `CREATE FUNCTION` is in a down section, which isn't analysed, started an up section. The
/// statements of the body after it were analysed without their function, and the analysis
/// that resumed after an edit reported them twice.
#[pgls_test_utils::db_test]
async fn the_body_of_a_function_in_a_down_section_is_skipped_with_it(test_db: PgPool) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || {
        let session = Session::new(folder.path(), Some(MigrationTool::Dbmate));
        let text = Session::text(&[
            53, 54, 2, 53, 54, 27, 54, 5, 43, 53, 53, 53, 5, 53, 54, 53, 53, 53, 53, 53, 53,
        ]);
        let edits = [
            Edit::InsertStatement(2805966909245323320, 54),
            Edit::ReplaceLine(10962183567683434407, 53),
        ];
        session.run(text, &edits, true).unwrap();
    })
    .await
    .unwrap();
}
