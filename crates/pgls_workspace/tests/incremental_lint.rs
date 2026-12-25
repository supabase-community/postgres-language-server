//! The analysis after an edit resumes where the edit is and keeps the diagnostics of the
//! statements before it. Random editing sessions check that the diagnostics after each edit are
//! those of a document opened on the same text: statements that change the catalog and the
//! session, statements whose rules look at the statements after them (triggers, transactions,
//! functions called before they are created), statements that don't parse, placeholder names and
//! migration sections, typed and deleted character by character or statement by statement.
//!
//! Files that start with functions that look at the statements after them have sessions of their
//! own, see [`LOOKAHEAD_STATEMENTS`]: an edit after such a function keeps what doesn't depend on
//! the statement it changes.
//!
//! Hover, inlay hints and semantic tokens, whose walk resumes from the checkpoints that the editor
//! requests leave, are checked the same way in one session in [`EDITOR_SESSIONS_EVERY`].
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
    PartialConfiguration, PartialLinterConfiguration, Rules,
    database::PartialDatabaseConfiguration, migrations::PartialMigrationsConfiguration,
};
use pgls_fs::PgLSPath;
use pgls_migrations::MigrationTool;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::{
    Workspace,
    features::{
        diagnostics::PullFileDiagnosticsParams, inlay_hints::PullInlayHintsParams,
        on_hover::OnHoverParams, semantic_tokens::PullSemanticTokensParams,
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

/// Hover, inlay hints and tokens are requested at every line after every edit, which costs about 14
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

/// The statements of the sessions whose file starts with statements that look at the statements
/// after them, the first [`LOOKING_AHEAD`] of these: trigger functions, which look at their
/// triggers and the tables of those, functions with a finding that a later statement can take
/// back, functions whose options a later `ALTER FUNCTION` sets, and a transaction. The others
/// create, change, rename and drop what they look at, or something else. One per line, so that an
/// edit of a line is one of a statement.
const LOOKAHEAD_STATEMENTS: &[&str] = &[
    "create function trg() returns trigger language plpgsql as $$ begin new.name := upper(new.nope); return new; end $$;",
    "create function trg2() returns trigger language plpgsql as $$ begin new.id := new.note; insert into b (id) select id from gone; return null; end $$;",
    "create function g() returns int language plpgsql as $$ declare r int; begin select count(*) into r from b where a_id = 1; return r; end $$;",
    "create function k() returns text language plpgsql as $$ begin return (select name from v) || f(1); end $$;",
    "create function def() returns int language sql security definer as $$ select 1 $$;",
    "create or replace function trg() returns trigger language plpgsql as $$ begin new.note := old.name; return new; end $$;",
    "begin;",
    "create table a (id int primary key, name text);",
    "create table a (id bigint, nope text, note int);",
    "create table b (id int, a_id int);",
    "create table b (id int, name text, note int);",
    "create table other.a (id int, note text);",
    "create table items2 (id int);",
    "create trigger a_trg before insert or update on a for each row execute function trg();",
    "create trigger b_trg before insert or update on b for each row execute function trg();",
    "create or replace trigger a_trg before insert or update on b for each row execute function trg2();",
    "create trigger items_trg after insert on items referencing new table as gone for each statement execute function trg2();",
    "create trigger a_trg2 after insert on a referencing new table as gone for each statement execute function trg2();",
    "drop trigger a_trg on a;",
    "drop trigger b_trg on b;",
    "alter trigger a_trg on b rename to b_trg3;",
    "alter table a add column note text;",
    "alter table a rename column name to nope;",
    "alter table a rename to c;",
    "alter table b drop column a_id;",
    "alter table a set schema other;",
    "drop table a;",
    "drop table b;",
    "create view v as select id, name from a;",
    "create function f(x int) returns text language sql as $$ select 'x' $$;",
    "drop function f(int);",
    "alter function def() set search_path = pg_catalog, pg_temp;",
    "alter function def() rename to def2;",
    "alter function trg() rename to trg2;",
    "drop function trg();",
    "create schema other;",
    "drop schema other cascade;",
    "drop schema public cascade;",
    "set search_path to other, public;",
    "comment on table a is 'x';",
    "-- a comment",
    "select * from a;",
    "select g(), k(), nope from b;",
    "create index a_id_idx on a (id);",
    "alter table :tbl add column x int;",
    "do $$ begin perform 1; end $$;",
    "do $$ begin create table d (id int); end $$;",
    "selec 1;",
    "commit;",
    "-- migrate:up",
    "-- migrate:down",
];

/// How many of [`LOOKAHEAD_STATEMENTS`] look at the statements after them.
const LOOKING_AHEAD: usize = 7;

/// The first of [`LOOKAHEAD_STATEMENTS`], the trigger function `trg`, and then the tables `a` and
/// `b` with the trigger that runs it on `a`: half of the sessions start with them, since random
/// statements rarely give a trigger function its table, and an edit only changes what the function
/// sees if it has one.
const TRIGGER_WITH_TABLE: [usize; 4] = [0, 7, 9, 13];

/// Characters that typing inserts: they start and end statements, strings and dollar quotes.
const TYPED: &[char] = &[' ', ';', 'a', '(', ')', '\'', '$', '\n', ':', '-', 'x'];

#[derive(Debug, Clone)]
enum Edit {
    /// Inserts the statement of the session's statements before the statement at the index, modulo the
    /// number of statements plus one.
    InsertStatement(usize, usize),
    /// Removes the line at the index, modulo the number of lines.
    RemoveLine(usize),
    /// Replaces the line at the index with a statement of the session's statements.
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
fn statement() -> BoxedStrategy<usize> {
    prop_oneof![
        1 => (STATEMENTS.len() - 2)..STATEMENTS.len(),
        4 => 0..STATEMENTS.len(),
    ]
    .boxed()
}

/// Where an edit is, modulo the number of lines or the length of the text: one in four is at
/// the start of the file.
fn at() -> impl Strategy<Value = usize> {
    prop_oneof![1 => Just(0), 3 => any::<usize>()]
}

/// An edit that inserts the statements that `statement` gives.
fn edit(statement: BoxedStrategy<usize>) -> impl Strategy<Value = Edit> {
    prop_oneof![
        (at(), statement.clone()).prop_map(|(at, s)| Edit::InsertStatement(at, s)),
        at().prop_map(Edit::RemoveLine),
        (at(), statement).prop_map(|(at, s)| Edit::ReplaceLine(at, s)),
        (at(), 0..TYPED.len()).prop_map(|(at, c)| Edit::Type(at, c)),
        (at(), 1..12usize).prop_map(|(at, n)| Edit::Delete(at, n)),
        (0..TYPED.len()).prop_map(Edit::TypeAgain),
    ]
}

impl Edit {
    /// The text after the edit, which takes its statements from `statements`. `last` is where the
    /// last edit changed the text. The statements are ASCII, so every offset is a char boundary.
    fn apply(&self, text: &str, last: usize, statements: &[&str]) -> String {
        let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
        match *self {
            Edit::InsertStatement(at, statement) => {
                let at = at % (lines.len() + 1);
                let line = format!("{}\n", statements[statement]);
                lines.insert(at, &line);
                lines.concat()
            }
            Edit::RemoveLine(at) if !lines.is_empty() => {
                lines.remove(at % lines.len());
                lines.concat()
            }
            Edit::ReplaceLine(at, statement) if !lines.is_empty() => {
                let line = format!("{}\n", statements[statement]);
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
    /// The statements that the text and the edits are put together from.
    statements: &'static [&'static str],
}

impl Session {
    fn new(
        folder: &Path,
        tool: Option<MigrationTool>,
        statements: &'static [&'static str],
    ) -> Self {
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
                    // Also those that are off by default, like the ones that look at a later
                    // `ALTER FUNCTION`.
                    linter: Some(PartialLinterConfiguration {
                        rules: Some(Rules {
                            all: Some(true),
                            ..Default::default()
                        }),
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
            statements,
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

    /// The diagnostics, and with `editor` the hover, inlay hints and semantic tokens of the
    /// document at `path` whose text is `text`. Hover is requested where the last edit changed the text, `edited`,
    /// like after a keystroke, then at two offsets and the
    /// fields of `NEW` and `OLD` of each line from the top, with the inlay
    /// hints of each line after it, like an editor scrolling through the file, and last the
    /// tokens of the whole file.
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
            // The fields of `NEW` and `OLD`, which are columns of the table of the triggers.
            for row in ["new.", "old."] {
                for (at, _) in line.match_indices(row) {
                    features.push(hover((start + at + row.len()).min(text.len())));
                }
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
        let tokens = self
            .workspace
            .pull_semantic_tokens(PullSemanticTokensParams {
                project_key: self.project_key,
                path: path.clone(),
                range: None,
                generation: None,
            })
            .unwrap();
        features.push(format!("tokens {tokens:?}"));
        (diagnostics, features)
    }

    /// The diagnostics and editor features of a document opened on `text`, see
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

    /// The text of the session's statements at the indices, one per line.
    fn text(&self, statements: &[usize]) -> String {
        statements
            .iter()
            .map(|statement| format!("{}\n", self.statements[*statement]))
            .collect()
    }

    /// Opens `text`, applies `edits` one by one and checks the diagnostics after each, and with
    /// `editor` the editor features, see [`Self::features`].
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
            let edited_text = edit.apply(&text, last, self.statements);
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
                    "after {edit:?} the diagnostics or editor features of\n{text}\ndiffer from a fresh document's:\nedited: {edited:#?}\nfresh: {fresh:#?}"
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
    run_sessions(
        &Session::new(folder, tool, STATEMENTS),
        prop::collection::vec(statement(), 1..24).boxed(),
        edit(statement()),
        EDITOR_SESSIONS_EVERY,
    );
}

/// Sessions whose file starts with statements that look at the statements after them, see
/// [`LOOKAHEAD_STATEMENTS`]. Only with a migration `tool` do the statements include the markers.
fn lookahead_sessions(folder: &Path, tool: Option<MigrationTool>) {
    let markers = if tool.is_some() { 0 } else { 2 };
    let statement = (0..LOOKAHEAD_STATEMENTS.len() - markers).boxed();
    let text = (
        any::<bool>(),
        prop::collection::vec(0..LOOKING_AHEAD, 1..5),
        prop::collection::vec(statement.clone(), 1..12),
    )
        .prop_map(|(with_table, looking_ahead, others)| {
            let mut text = Vec::new();
            if with_table {
                text.extend(TRIGGER_WITH_TABLE);
            }
            text.extend(looking_ahead);
            text.extend(others);
            text
        });
    run_sessions(
        &Session::new(folder, tool, LOOKAHEAD_STATEMENTS),
        text.boxed(),
        edit(statement),
        // The files are shorter, and what a trigger function resolved is only seen in the editor
        // features.
        2,
    );
}

/// Runs sessions of up to 11 edits of `edit` on files of the statements `text`. One in
/// `editor_every` checks the editor features.
fn run_sessions(
    session: &Session,
    text: BoxedStrategy<Vec<usize>>,
    edit: impl Strategy<Value = Edit>,
    editor_every: u32,
) {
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
    let editor = prop::bool::weighted(1.0 / f64::from(editor_every));
    let strategy = (text, prop::collection::vec(edit, 1..12), editor);
    runner
        .run(&strategy, |(statements, edits, editor)| {
            session.run(session.text(&statements), &edits, editor)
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

#[pgls_test_utils::db_test]
async fn diagnostics_after_edits_below_statements_that_look_ahead_are_those_of_a_fresh_document(
    test_db: PgPool,
) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || lookahead_sessions(folder.path(), None))
        .await
        .unwrap();
}

#[pgls_test_utils::db_test]
async fn diagnostics_after_edits_of_a_migration_that_looks_ahead_are_those_of_a_fresh_document(
    test_db: PgPool,
) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || {
        lookahead_sessions(folder.path(), Some(MigrationTool::Dbmate))
    })
    .await
    .unwrap();
}

/// The last edit of each session changes something that a statement above it looked for, and with
/// it the diagnostics of that statement, which random sessions seldom do. The edits before it
/// leave the checkpoint that the analysis would resume from without looking.
#[pgls_test_utils::db_test]
async fn an_edit_of_what_a_statement_looked_for_changes_its_diagnostics(test_db: PgPool) {
    const DEF: usize = 4;
    const TRG: usize = 0;
    const TABLE: usize = 7;
    const TRIGGER: usize = 13;
    const DROP_TRIGGER: usize = 18;
    const RENAME_TRIGGER: usize = 20;
    const SET_SEARCH_PATH: usize = 31;
    const DROP_SCHEMA: usize = 37;
    const SELECT: usize = 41;
    // The file, and the last edit: the line and the statement to insert there.
    let cases: [(&str, &[usize], (usize, usize)); 4] = [
        (
            "an `ALTER FUNCTION` of the function",
            &[DEF, TABLE, SELECT],
            (5, SET_SEARCH_PATH),
        ),
        (
            "a `DROP SCHEMA` before the `ALTER FUNCTION`",
            &[DEF, TABLE, SELECT, SET_SEARCH_PATH],
            (3, DROP_SCHEMA),
        ),
        (
            "a trigger that runs the function",
            &[TRG, TABLE, SELECT],
            (5, TRIGGER),
        ),
        (
            "a rename of a trigger with the name of a dropped one",
            &[TABLE, TRIGGER, DROP_TRIGGER, TRG, SELECT],
            (7, RENAME_TRIGGER),
        ),
    ];
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || {
        let session = Session::new(folder.path(), None, LOOKAHEAD_STATEMENTS);
        for (name, statements, (line, statement)) in cases {
            let text = session.text(statements);
            // After the `SELECT` of the file.
            let after_select = 1 + statements.iter().position(|s| *s == SELECT).unwrap();
            let last = Edit::InsertStatement(line, statement);
            let edits = [
                Edit::InsertStatement(after_select, SELECT),
                Edit::InsertStatement(after_select + 1, SELECT),
                last.clone(),
            ];
            session.run(text.clone(), &edits, false).expect(name);

            // The diagnostics of the statement above the edit are others after it.
            let function = |text: &str| {
                session
                    .fresh(text, 0, false)
                    .0
                    .into_iter()
                    .filter(|diagnostic| {
                        diagnostic.contains("requireFunctionSearchPath")
                            || diagnostic.contains("unknownColumn")
                    })
                    .count()
            };
            let before = edits[..2]
                .iter()
                .fold(text, |text, edit| edit.apply(&text, 0, session.statements));
            let after = last.apply(&before, 0, session.statements);
            assert_ne!(function(&before), function(&after), "{name}");
        }
    })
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
        let session = Session::new(folder.path(), Some(MigrationTool::Dbmate), STATEMENTS);
        let text = session.text(&[29, 53, 5, 31, 3, 1, 14, 11, 28, 0, 48, 2, 0, 0, 0]);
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
        let session = Session::new(folder.path(), Some(MigrationTool::Dbmate), STATEMENTS);
        let text = session.text(&[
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
