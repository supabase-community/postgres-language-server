//! The analysis after an edit resumes where the edit is and keeps the diagnostics of the
//! statements before it. Random editing sessions check that the diagnostics after each edit are
//! those of a document opened on the same text: statements that change the catalog and the
//! session, statements whose rules look at the statements after them (triggers, transactions,
//! functions called before they are created), statements that don't parse, placeholder names and
//! migration sections, typed and deleted character by character or statement by statement.
//!
//! Files that start with functions that look at the statements after them have sessions of their
//! own, see [`LOOKAHEAD_STATEMENTS`]: an edit after such a function keeps what doesn't depend on
//! the statement it changes. So do files put together from real SQL: the Postgres regression
//! tests, and the files of the directory [`SQL_DIR`]. Some edits swap the database schema under
//! the document instead of changing its text.
//!
//! In builds with debug assertions, the workspace also checks each analysis and what each request
//! takes from the caches itself, see `workspace/server/self_check.rs`.
//!
//! `PROPTEST_CASES` sets the number of sessions of each test, and the tests print how many edits
//! they made.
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

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
};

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

/// The number of sessions of [`SCENARIOS`], without `PROPTEST_CASES`. With one of the seven rules
/// of what an edit invalidates broken, this many find it in every one of six runs, without the
/// self-checks of the workspace; half as many missed one now and then.
const LOOKAHEAD_SESSIONS_DEFAULT: u32 = 384;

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

/// A file that starts with statements that look at the statements after them, and the statements
/// that change what they see: most of the statements that the edits of a session insert are of its
/// scenario, since random ones rarely meet. The statements of [`LOOKAHEAD_STATEMENTS`] by how they
/// start.
struct Scenario {
    file: &'static [&'static str],
    /// The index in `file` of the statement that looks ahead. Half of the edits are below it, near
    /// it: one above it analyses it again whatever it looked at.
    looks_ahead: usize,
    changes: &'static [&'static str],
}

const SCENARIOS: &[Scenario] = &[
    // The table of a trigger function's triggers.
    Scenario {
        file: &[
            "create function trg() ",
            "create table a (id int primary",
            "create table b (id int, a_id",
            "create trigger a_trg ",
        ],
        looks_ahead: 0,
        changes: &[
            "alter table a rename column",
            "alter table a add column",
            "drop table a;",
        ],
    },
    // The triggers of a trigger function.
    Scenario {
        file: &[
            "create function trg() ",
            "create table a (id int primary",
            "create table b (id int, name",
        ],
        looks_ahead: 0,
        changes: &[
            "create trigger a_trg ",
            "create trigger b_trg ",
            "drop trigger a_trg ",
            "create or replace trigger a_trg ",
        ],
    },
    // A trigger that was dropped before the function: a rename may have been of another one.
    Scenario {
        file: &[
            "create table a (id int primary",
            "create trigger a_trg ",
            "drop trigger a_trg ",
            "create function trg() ",
        ],
        looks_ahead: 3,
        changes: &["alter trigger a_trg "],
    },
    Scenario {
        file: &[
            "create table a (id int primary",
            "create trigger a_trg ",
            "drop trigger a_trg ",
            "create function trg() ",
        ],
        looks_ahead: 3,
        changes: &["alter table a rename to", "alter table a set schema"],
    },
    // The options that a function gets later.
    Scenario {
        file: &["create function def() "],
        looks_ahead: 0,
        changes: &["alter function def() set", "alter function def() rename"],
    },
    Scenario {
        file: &[
            "create function def() ",
            "create schema other;",
            "create table items2 ",
            "select * from a;",
            "-- a comment",
            "alter function def() set",
        ],
        looks_ahead: 0,
        changes: &["drop schema public "],
    },
    // Findings that a later statement takes back.
    Scenario {
        file: &["create function g() ", "create function k() "],
        looks_ahead: 0,
        changes: &[
            "create table b (id int, a_id",
            "create view v ",
            "create function f(",
            "drop table b",
        ],
    },
    Scenario {
        file: &["create function trg2() ", "create trigger items_trg "],
        looks_ahead: 0,
        changes: &["create trigger a_trg2 ", "create table a (id bigint"],
    },
    Scenario {
        file: &["begin;"],
        looks_ahead: 0,
        changes: &["commit;"],
    },
];

/// The indices in [`LOOKAHEAD_STATEMENTS`] of the statements that start like `starts`.
fn indices(starts: &[&str]) -> Vec<usize> {
    starts
        .iter()
        .map(|start| {
            LOOKAHEAD_STATEMENTS
                .iter()
                .position(|statement| statement.starts_with(start))
                .expect(start)
        })
        .collect()
}

/// The environment variable with a directory of `.sql` files, whose statements make up a third
/// kind of sessions along with those of the Postgres regression tests.
const SQL_DIR: &str = "PGLS_SESSIONS_SQL_DIR";

/// The sessions on real SQL, without `PROPTEST_CASES`. Their files are longer.
const SQL_SESSIONS_DEFAULT: u32 = 48;

/// How many consecutive statements of a file a session on real SQL takes: more than most tests of
/// a feature have in the regression files, and few enough for the self-checks of the workspace.
const SQL_STATEMENTS_MAX: usize = 40;

/// Longer statements are left out of the sessions on real SQL: few statements are longer, and
/// hover is requested on each of their lines.
const SQL_STATEMENT_BYTES_MAX: usize = 3_000;

/// Characters that typing inserts: they start and end statements, strings and dollar quotes.
const TYPED: &[char] = &[' ', ';', 'a', '(', ')', '\'', '$', '\n', ':', '-', 'x'];

/// `Statement`s are the lines of the text, or its statements in the sessions on real SQL.
#[derive(Debug, Clone)]
enum Edit {
    /// Inserts the statement of the session's statements before the statement at the index, modulo the
    /// number of statements plus one.
    InsertStatement(usize, usize),
    /// Inserts the statement where the last edit changed the text, whose analysis left a
    /// checkpoint there.
    InsertAgain(usize),
    /// Adds the statement at the end.
    Append(usize),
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
    /// Gives the database the schema of the file at the index of [`SCHEMAS`].
    SwapSchema(usize),
}

/// The schema files of the database, see [`schema_folder`].
const SCHEMAS: [&str; 2] = ["schema.json", "schema_with_triggers.json"];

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
fn at() -> BoxedStrategy<usize> {
    prop_oneof![1 => Just(0), 3 => any::<usize>()].boxed()
}

/// An edit at `at` that inserts the statements that `statement` gives. `typing` edits for every
/// four of whole statements are keystrokes.
fn edit(
    at: BoxedStrategy<usize>,
    statement: BoxedStrategy<usize>,
    typing: u32,
) -> impl Strategy<Value = Edit> {
    let statements = prop_oneof![
        3 => (at.clone(), statement.clone()).prop_map(|(at, s)| Edit::InsertStatement(at, s)),
        3 => statement.clone().prop_map(Edit::InsertAgain),
        2 => statement.clone().prop_map(Edit::Append),
        3 => at.clone().prop_map(Edit::RemoveLine),
        3 => (at.clone(), statement).prop_map(|(at, s)| Edit::ReplaceLine(at, s)),
        1 => (0..SCHEMAS.len()).prop_map(Edit::SwapSchema),
    ];
    let keystrokes = prop_oneof![
        (at.clone(), 0..TYPED.len()).prop_map(|(at, c)| Edit::Type(at, c)),
        (at, 1..12usize).prop_map(|(at, n)| Edit::Delete(at, n)),
        (0..TYPED.len()).prop_map(Edit::TypeAgain),
    ];
    prop_oneof![4 => statements, typing => keystrokes]
}

/// The last char boundary of `text` at or before `at`.
fn boundary(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0)
}

impl Edit {
    /// The text after the edit, which takes its statements from `statements`, modulo their number.
    /// `last` is where the last edit changed the text. `split` splits the text into its lines, or
    /// its statements.
    fn apply(
        &self,
        text: &str,
        last: usize,
        statements: &[&str],
        split: fn(&str) -> Vec<&str>,
    ) -> String {
        let mut lines = split(text);
        let line = |statement: usize| format!("{}\n", statements[statement % statements.len()]);
        match *self {
            Edit::InsertStatement(at, statement) => {
                let at = at % (lines.len() + 1);
                let line = line(statement);
                lines.insert(at, &line);
                lines.concat()
            }
            Edit::InsertAgain(statement) => {
                let mut end = 0;
                let at = lines
                    .iter()
                    .position(|line| {
                        end += line.len();
                        end > last
                    })
                    .unwrap_or(lines.len());
                let line = line(statement);
                lines.insert(at, &line);
                lines.concat()
            }
            Edit::Append(statement) => format!("{text}{}", line(statement)),
            Edit::RemoveLine(at) if !lines.is_empty() => {
                lines.remove(at % lines.len());
                lines.concat()
            }
            Edit::ReplaceLine(at, statement) if !lines.is_empty() => {
                let line = line(statement);
                let at = at % lines.len();
                lines[at] = &line;
                lines.concat()
            }
            Edit::Type(at, c) => {
                let mut text = text.to_string();
                text.insert(boundary(&text, at % (text.len() + 1)), TYPED[c]);
                text
            }
            Edit::TypeAgain(c) => {
                let mut text = text.to_string();
                text.insert(boundary(&text, last), TYPED[c]);
                text
            }
            Edit::Delete(at, n) if !text.is_empty() => {
                let at = boundary(text, at % text.len());
                let end = boundary(text, at + n).max(at);
                format!("{}{}", &text[..at], &text[end..])
            }
            Edit::RemoveLine(_)
            | Edit::ReplaceLine(..)
            | Edit::Delete(..)
            | Edit::SwapSchema(_) => text.to_string(),
        }
    }
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// The statements of `text`, each up to the start of the next one, so that they are the text
/// together.
fn split_statements(text: &str) -> Vec<&str> {
    let ranges = pgls_statement_splitter::split(text).ranges;
    let starts = ranges
        .iter()
        .skip(1)
        .map(|range| usize::from(range.start()));
    let ends: Vec<usize> = starts.chain([text.len()]).collect();
    let mut start = 0;
    ends.into_iter()
        .map(|end| {
            let statement = &text[start..end];
            start = end;
            statement
        })
        .collect()
}

/// A workspace whose catalog is that of the test database, from a schema file, so that the
/// typecheck rules run without database calls.
struct Session {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    edited: PgLSPath,
    fresh: PgLSPath,
    folder: PathBuf,
    tool: Option<MigrationTool>,
    /// The statements that the text and the edits are put together from.
    statements: Vec<String>,
    /// How [`Edit`]s split the text.
    split: fn(&str) -> Vec<&str>,
    /// The number of edits made.
    edits: Cell<u64>,
}

impl Session {
    fn new(folder: &Path, tool: Option<MigrationTool>, statements: &[&str]) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: Some(folder.to_path_buf()),
                real_path: None,
            })
            .unwrap();
        let path = |name: &str| PgLSPath::new(folder.join(name));
        let session = Self {
            workspace,
            project_key,
            edited: path("20250301120000_edited.sql"),
            fresh: path("20250301120000_fresh.sql"),
            folder: folder.to_path_buf(),
            tool,
            statements: statements.iter().map(ToString::to_string).collect(),
            split: lines,
            edits: Cell::new(0),
        };
        session.use_schema(SCHEMAS[0]);
        session
    }

    /// Makes the database one with the schema of the file `schema`.
    fn use_schema(&self, schema: &str) {
        self.workspace
            .update_settings(UpdateSettingsParams {
                project_key: self.project_key,
                configuration: PartialConfiguration {
                    db: Some(PartialDatabaseConfiguration {
                        disable_connection: Some(true),
                        schema_file: Some(schema.into()),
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
                    migrations: self.tool.map(|tool| PartialMigrationsConfiguration {
                        tool: Some(tool),
                        // The down sections aren't analysed.
                        lint_down: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: Some(self.folder.clone()),
                replace: true,
            })
            .unwrap();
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
            .map(|statement| format!("{}\n", self.statements[*statement % self.statements.len()]))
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
        let statements: Vec<&str> = self.statements.iter().map(String::as_str).collect();
        let mut text = text;
        let mut result = Ok(());
        prop_assert_eq!(
            self.features(&self.edited, &text, 0, editor),
            self.fresh(&text, 0, editor)
        );
        // Where the last edit changed the text.
        let mut last = 0;
        for (version, edit) in (2..).zip(edits) {
            self.edits.set(self.edits.get() + 1);
            if let Edit::SwapSchema(schema) = edit {
                self.use_schema(SCHEMAS[*schema]);
            }
            let edited_text = edit.apply(&text, last, &statements, self.split);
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
                    "after {edit:?}, the last of {edits:?}, the diagnostics or editor features of\n{text}\ndiffer from a fresh document's:\nedited: {edited:#?}\nfresh: {fresh:#?}"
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
        self.use_schema(SCHEMAS[0]);
        result
    }
}

fn sessions(folder: &Path, tool: Option<MigrationTool>) {
    run_sessions(
        &Session::new(folder, tool, STATEMENTS),
        (
            prop::collection::vec(statement(), 1..24),
            prop::collection::vec(edit(at(), statement(), 4), 1..12),
        ),
        SESSIONS_DEFAULT,
        EDITOR_SESSIONS_EVERY,
    );
}

/// Sessions on the files of [`SCENARIOS`]. Only with a migration `tool` do the statements include
/// the markers.
fn lookahead_sessions(folder: &Path, tool: Option<MigrationTool>) {
    let markers = if tool.is_some() { 0 } else { 2 };
    let any_statement = 0..LOOKAHEAD_STATEMENTS.len() - markers;
    let strategy = (0..SCENARIOS.len()).prop_flat_map(move |scenario| {
        let Scenario {
            file,
            looks_ahead,
            changes,
        } = &SCENARIOS[scenario];
        let file = indices(file);
        let statement = prop_oneof![
            3 => prop::sample::select(indices(changes)),
            1 => any_statement.clone(),
        ]
        .boxed();
        let at = prop_oneof![looks_ahead + 1..=file.len() + 1, any::<usize>()].boxed();
        let text = prop::collection::vec(any_statement.clone(), 0..4)
            .prop_map(move |others| [file.clone(), others].concat());
        (text, prop::collection::vec(edit(at, statement, 1), 2..12))
    });
    run_sessions(
        &Session::new(folder, tool, LOOKAHEAD_STATEMENTS),
        strategy,
        LOOKAHEAD_SESSIONS_DEFAULT,
        // The files are shorter, and what a trigger function resolved is only seen in the editor
        // features.
        2,
    );
}

/// The statements of the Postgres regression tests and of the files of [`SQL_DIR`], by file, those
/// of files with trigger functions first, with their number.
fn sql_files() -> (Vec<Vec<String>>, usize) {
    let regress = pgls_postgres_regress::data_dir().join("18/sql");
    let read = |folder: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "sql"))
            .collect()
    };
    let mut paths = read(&regress);
    if let Some(folder) = std::env::var_os(SQL_DIR) {
        paths.extend(read(Path::new(&folder)));
    }
    paths.sort_unstable();
    let texts = paths
        .iter()
        .map(|path| pgls_postgres_regress::preprocess(&std::fs::read_to_string(path).unwrap()));
    let (with_triggers, others): (Vec<String>, Vec<String>) =
        texts.partition(|text| text.to_lowercase().contains("returns trigger"));
    let trigger_files = with_triggers.len();
    let files = with_triggers
        .iter()
        .chain(&others)
        .map(|text| {
            split_statements(text)
                .into_iter()
                .filter(|statement| statement.len() <= SQL_STATEMENT_BYTES_MAX)
                .map(|statement| statement.trim_end().to_string())
                .collect()
        })
        .filter(|statements: &Vec<String>| !statements.is_empty())
        .collect();
    (files, trigger_files)
}

/// Sessions on consecutive statements of a file of [`sql_files`], half of them of one with trigger
/// functions. The edits insert the statements again elsewhere, so that they meet their names.
fn sql_sessions(folder: &Path) {
    let (files, trigger_files) = sql_files();
    let (cases, mut runner) = runner(SQL_SESSIONS_DEFAULT);
    let mut session = Session::new(folder, None, &[]);
    session.split = split_statements;
    let session = RefCell::new(session);
    let strategy = (
        prop_oneof![0..trigger_files, 0..files.len()],
        any::<prop::sample::Index>(),
        1..SQL_STATEMENTS_MAX,
        prop::collection::vec(edit(at(), any::<usize>().boxed(), 2), 1..12),
        prop::bool::weighted(1.0 / f64::from(EDITOR_SESSIONS_EVERY)),
    );
    runner
        .run(&strategy, |(file, start, len, edits, editor)| {
            let file = &files[file];
            let start = start.index(file.len());
            let mut session = session.borrow_mut();
            session.statements = file[start..(start + len).min(file.len())].to_vec();
            let statements: Vec<usize> = (0..session.statements.len()).collect();
            session.run(session.text(&statements), &edits, editor)
        })
        .unwrap();
    println!(
        "{cases} sessions on real SQL, {} edits",
        session.borrow().edits.get()
    );
}

/// Runs the number of sessions of `PROPTEST_CASES`, or `default`.
fn runner(default: u32) -> (u32, TestRunner) {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(default);
    let runner = TestRunner::new(ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    (cases, runner)
}

/// Runs sessions of the indices of the statements of a file, and the edits of it. One in
/// `editor_every` checks the editor features.
fn run_sessions(
    session: &Session,
    sessions: impl Strategy<Value = (Vec<usize>, Vec<Edit>)>,
    default: u32,
    editor_every: u32,
) {
    let (cases, mut runner) = runner(default);
    // Part of the input, so that shrinking a failure keeps checking what failed.
    let editor = prop::bool::weighted(1.0 / f64::from(editor_every));
    runner
        .run(&(sessions, editor), |((statements, edits), editor)| {
            session.run(session.text(&statements), &edits, editor)
        })
        .unwrap();
    println!("{cases} sessions, {} edits", session.edits.get());
}

/// A folder with the files of [`SCHEMAS`]: the snapshot of the test database with a table `items`,
/// and one that also has the objects of the scenarios, with triggers.
async fn schema_folder(test_db: &PgPool) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    let changes = [
        "create table items (id int, name text);",
        "create table a (id int primary key, name text, extra int);
         create table b (id int, note text);
         create function trg() returns trigger language plpgsql as $$ begin return new; end $$;
         create trigger a_trg before insert on a for each row execute function trg();
         create function def() returns int language sql as $$ select 1 $$;",
    ];
    for (change, name) in changes.into_iter().zip(SCHEMAS) {
        test_db.execute(change).await.unwrap();
        let snapshot = pgls_catalog::Snapshot::load(test_db).await.unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        std::fs::write(folder.path().join(name), json).unwrap();
    }
    folder
}

#[pgls_test_utils::db_test]
async fn diagnostics_after_edits_of_real_sql_are_those_of_a_fresh_document(test_db: PgPool) {
    let folder = schema_folder(&test_db).await;
    tokio::task::spawn_blocking(move || sql_sessions(folder.path()))
        .await
        .unwrap();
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
            let before = edits[..2].iter().fold(text, |text, edit| {
                edit.apply(&text, 0, LOOKAHEAD_STATEMENTS, lines)
            });
            let after = last.apply(&before, 0, LOOKAHEAD_STATEMENTS, lines);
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
