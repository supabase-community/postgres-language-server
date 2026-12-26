//! A file that is edited keeps its caches, so random sessions check that what the WASM entry
//! points return after each step is what a fresh workspace with the same files, schema and
//! configuration returns: edits of two files, texts that don't change or change as a whole, files
//! that are removed and inserted again, schemas that are swapped, configurations that ignore files,
//! formatting between the edits, and LSP clients that repeat versions and notifications.
//!
//! For a long run, `PGLS_EDIT_SESSIONS` sets the number of sessions, `PGLS_EDIT_SQL` more SQL to
//! put the files together from, as files and folders separated by `:`, and `PGLS_EDIT_SCHEMA` a
//! schema file to use besides the small ones.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use pgls_wasm::{LspHandler, Workspace};
use serde_json::{Value, json};

/// The sessions of each test, without `PGLS_EDIT_SESSIONS`.
const SESSIONS_DEFAULT: u64 = 60;
const STEPS_PER_SESSION: usize = 25;

/// The threads that run the sessions, and their stack, for the deep statements of a long run.
const THREADS_MAX: usize = 4;
const STACK_BYTES: usize = 32 * 1024 * 1024;

/// The longest statement that is taken from `PGLS_EDIT_SQL`, so that every step stays fast.
const STATEMENT_BYTES_MAX: usize = 4_000;

/// The statements next to each other in a file of `PGLS_EDIT_SQL` that a session picks from. They
/// use the same objects.
const STATEMENTS_PER_SESSION: usize = 24;

/// The statements the files are put together from. They create, change and use the same few
/// objects, so that an edit of one changes what the later ones see.
const STATEMENTS: &[&str] = &[
    "create table a (id int primary key, name text);",
    "create table b (id int, a_id int references a (id));",
    "alter table a add column note text;",
    "alter table a drop column name;",
    "alter table a alter column id type bigint;",
    "alter table users drop column email;",
    "drop table a;",
    "select name, note from a;",
    "select nope from users;",
    "select id + 'x' from users where name = 'ü😀';",
    "create index a_id_idx on a (id);",
    "create index concurrently a_name_idx on a (name);",
    "begin;",
    "commit;",
    "create function f(x int) returns int language sql as $$ select x + 1 $$;",
    "select f(1), f('a');",
    "create function g() returns int language plpgsql as $$\ndeclare r int;\nbegin\n  select nope into r from users;\n  return r;\nend $$;",
    "selec 1;",
    "create table (;",
    "vacuum a;",
    "reindex index my_index;",
    "-- a comment",
    "-- pgls-ignore banDropTable",
    "-- migrate:up transaction:false",
    "-- migrate:down",
];

/// Characters that typing inserts: they start and end statements, strings and dollar quotes.
const TYPED: &[&str] = &[" ", ";", "a", "(", ")", "'", "$", "\n", "-", "é"];

/// The configurations of a session, in the shape of the configuration file. A file over a
/// `maxSize` has no statements. The last three ignore one of the files or both.
fn configurations() -> [Value; 8] {
    [
        json!({}),
        json!({"migrations": {"tool": "dbmate"}}),
        json!({"linter": {"rules": {"banDropColumn": "off"}}}),
        json!({"format": {"keywordCase": "upper"}}),
        json!({"files": {"maxSize": 150}}),
        json!({"files": {"ignore": ["**/a*"]}}),
        json!({"files": {"ignore": ["**/b*", "Untitled*", "untitled*"]}}),
        json!({"files": {"include": ["other.sql"]}, "migrations": {"tool": "goose"}}),
    ]
}

/// A schema with the table `users` of the columns.
fn schema(columns: &[(&str, u32, &str)]) -> String {
    let columns: Vec<Value> = columns
        .iter()
        .zip(1..)
        .map(|((name, type_id, type_name), number)| {
            json!({
                "name": name, "table_name": "users", "table_oid": 1,
                "class_kind": "OrdinaryTable", "number": number, "schema_name": "public",
                "type_id": type_id, "type_name": type_name, "is_nullable": true,
                "is_primary_key": false, "is_unique": false, "default_expr": null,
                "varchar_length": null, "comment": null
            })
        })
        .collect();
    json!({
        "schemas": [{
            "id": 1, "name": "public", "owner": "postgres", "allowed_users": [],
            "allowed_creators": [], "table_count": 1, "view_count": 0, "function_count": 0,
            "comment": null
        }],
        "tables": [{
            "id": 1, "schema": "public", "name": "users", "rls_enabled": false,
            "rls_forced": false, "replica_identity": "Default", "table_kind": "Ordinary",
            "live_rows_estimate": 0, "dead_rows_estimate": 0, "comment": null
        }],
        "columns": columns,
        "typing_metadata": true
    })
    .to_string()
}

/// What the sessions are put together from.
struct Pool {
    schemas: Vec<String>,
    /// The statements of [`STATEMENTS`], then those of each file of `PGLS_EDIT_SQL`.
    sources: Vec<Vec<String>>,
}

impl Pool {
    fn new() -> Self {
        let mut schemas = vec![
            schema(&[
                ("id", 23, "integer"),
                ("email", 25, "text"),
                ("name", 25, "text"),
            ]),
            schema(&[("id", 25, "text"), ("nope", 23, "integer")]),
        ];
        if let Some(path) = std::env::var_os("PGLS_EDIT_SCHEMA") {
            schemas.push(std::fs::read_to_string(path).unwrap());
        }
        let mut sources = vec![STATEMENTS.iter().map(ToString::to_string).collect()];
        let mut paths: Vec<PathBuf> = std::env::var_os("PGLS_EDIT_SQL")
            .iter()
            .flat_map(std::env::split_paths)
            .collect();
        let splitter = Workspace::new();
        while let Some(path) = paths.pop() {
            if path.is_dir() {
                let entries = std::fs::read_dir(path).unwrap();
                paths.extend(entries.map(|entry| entry.unwrap().path()));
                paths.sort();
            } else if path.extension().is_some_and(|extension| extension == "sql") {
                let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
                let statements: Vec<String> = splitter
                    .split_statements(&text)
                    .into_iter()
                    .map(|statement| statement.sql)
                    .filter(|sql| sql.len() <= STATEMENT_BYTES_MAX && !sql.contains('\0'))
                    .collect();
                if !statements.is_empty() {
                    sources.push(statements);
                }
            }
        }
        Self { schemas, sources }
    }

    /// The statements of a session: some that follow each other in a source.
    fn statements(&self, rng: &mut Rng) -> &[String] {
        let source = &self.sources[rng.below(self.sources.len())];
        let start = rng.below(source.len().saturating_sub(STATEMENTS_PER_SESSION) + 1);
        &source[start..source.len().min(start + STATEMENTS_PER_SESSION)]
    }
}

/// Runs `session` with the seeds of all sessions, and prints how many steps and comparisons they
/// made.
fn run_sessions(session: impl Fn(&Pool, u64) -> (usize, usize) + Sync) {
    let sessions = std::env::var("PGLS_EDIT_SESSIONS")
        .ok()
        .and_then(|sessions| sessions.parse().ok())
        .unwrap_or(SESSIONS_DEFAULT);
    let pool = Pool::new();
    let next = AtomicU64::new(1);
    let (steps, compared) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS_MAX)
            .map(|_| {
                let work = || {
                    loop {
                        let seed = next.fetch_add(1, Ordering::Relaxed);
                        if seed > sessions {
                            break;
                        }
                        let (stepped, checked) = session(&pool, seed);
                        steps.fetch_add(stepped, Ordering::Relaxed);
                        compared.fetch_add(checked, Ordering::Relaxed);
                    }
                };
                std::thread::Builder::new()
                    .stack_size(STACK_BYTES)
                    .spawn_scoped(scope, work)
                    .unwrap()
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    });
    println!(
        "{sessions} sessions, {} steps, {} results compared",
        steps.into_inner(),
        compared.into_inner()
    );
}

/// A small deterministic random number generator (xorshift), so that a failure reproduces.
struct Rng(u64);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(end).unwrap()).unwrap()
    }

    /// Whether an event of the probability `1 / n` happens.
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// An offset in `text`, in bytes.
    fn offset(&mut self, text: &str) -> usize {
        let mut offset = self.below(text.len() + 1);
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    /// A text of a few of `statements`.
    fn text(&mut self, statements: &[String]) -> String {
        (0..self.below(12))
            .map(|_| format!("{}\n", statements[self.below(statements.len())]))
            .collect()
    }

    /// `text` after a random edit of a line or a few characters, now and then the same text or
    /// another one.
    fn edit(&mut self, text: &str, statements: &[String]) -> String {
        match self.below(20) {
            0 => return text.to_string(),
            1 => return self.text(statements),
            _ => {}
        }
        let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
        let at = self.below(lines.len() + 1);
        let statement = format!("{}\n", statements[self.below(statements.len())]);
        let offset = self.offset(text);
        match self.below(6) {
            0 | 1 => lines.insert(at, &statement),
            2 if at < lines.len() => lines[at] = &statement,
            3 if at < lines.len() => {
                lines.remove(at);
            }
            4 => {
                let deleted = 1 + self.below(8);
                let rest: String = text[offset..].chars().skip(deleted).collect();
                return format!("{}{rest}", &text[..offset]);
            }
            _ => {
                let typed = TYPED[self.below(TYPED.len())];
                return format!("{}{typed}{}", &text[..offset], &text[offset..]);
            }
        }
        lines.concat()
    }
}

/// What a workspace was told.
#[derive(Debug, Default)]
struct Inputs {
    files: BTreeMap<&'static str, String>,
    schema: Option<usize>,
    configuration: usize,
}

enum Step {
    Insert(&'static str),
    Remove(&'static str),
    Schema(Option<usize>),
    Configure(usize),
    /// Formats the file with options, which only apply to this call.
    Format(&'static str),
}

impl Inputs {
    /// Picks the next step and applies it to the inputs. Most steps are edits.
    fn step(
        &mut self,
        rng: &mut Rng,
        paths: [&'static str; 2],
        pool: &Pool,
        statements: &[String],
    ) -> Step {
        let path = paths[rng.below(2)];
        match rng.below(16) {
            0 if self.files.contains_key(path) => {
                self.files.remove(path);
                Step::Remove(path)
            }
            1 | 2 => {
                self.schema = rng.below(pool.schemas.len() + 1).checked_sub(1);
                Step::Schema(self.schema)
            }
            3 | 4 => {
                self.configuration = rng.below(configurations().len());
                Step::Configure(self.configuration)
            }
            5 if self.files.contains_key(path) => Step::Format(path),
            _ => {
                let text = match self.files.get(path) {
                    Some(text) => rng.edit(text, statements),
                    None => rng.text(statements),
                };
                self.files.insert(path, text);
                Step::Insert(path)
            }
        }
    }

    /// The message of a failed comparison.
    fn context(&self, seed: u64, step: usize) -> String {
        format!("seed {seed}, step {step}: {self:#?}")
    }
}

/// What the Workspace API returns for the file at `path`, with the cursor at `offset`.
fn reads(workspace: &Workspace, path: &str, offset: usize) -> Vec<String> {
    let offset = u32::try_from(offset).unwrap();
    vec![
        format!("{:?}", workspace.lint(path)),
        format!("{:?}", workspace.format(path, "")),
        // The analysis that formatting kept.
        format!("{:?}", workspace.lint(path)),
        format!("{:?}", workspace.hover(path, offset)),
        format!("{:?}", workspace.complete(path, offset)),
        format!("{:?}", workspace.definition(path, offset)),
        format!("{:?}", workspace.references(path, offset, true)),
        format!("{:?}", workspace.code_actions(path, offset)),
        format!("{:?}", workspace.fix_file(path, true)),
    ]
}

fn workspace_session(pool: &Pool, seed: u64) -> (usize, usize) {
    let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
    let statements = pool.statements(&mut rng);
    let mut inputs = Inputs::default();
    let mut edited = Workspace::new();
    let mut compared = 0;
    for step in 0..STEPS_PER_SESSION {
        match inputs.step(&mut rng, ["/a.sql", "/b.sql"], pool, statements) {
            Step::Insert(path) => edited.insert_file(path, &inputs.files[path]),
            Step::Remove(path) => {
                edited.remove_file(path);
                assert!(edited.lint(path).is_err());
                if rng.one_in(4) {
                    edited.remove_file(path);
                }
            }
            Step::Schema(Some(schema)) => edited.set_schema(&pool.schemas[schema]).unwrap(),
            Step::Schema(None) => edited.clear_schema(),
            Step::Configure(configuration) => {
                let configuration = &configurations()[configuration];
                edited.configure(&configuration.to_string()).unwrap();
            }
            Step::Format(path) => {
                edited
                    .format(path, r#"{"keywordCase":"upper","indentSize":7}"#)
                    .unwrap();
            }
        }
        // Not after each step, so that some changes add up before the next read.
        if rng.one_in(3) {
            continue;
        }

        let mut fresh = Workspace::new();
        fresh
            .configure(&configurations()[inputs.configuration].to_string())
            .unwrap();
        if let Some(schema) = inputs.schema {
            fresh.set_schema(&pool.schemas[schema]).unwrap();
        }
        for (path, text) in &inputs.files {
            fresh.insert_file(path, text);
            let offset = rng.offset(text);
            let expected = reads(&fresh, path, offset);
            compared += expected.len();
            assert_eq!(
                reads(&edited, path, offset),
                expected,
                "{path} at {offset}, {}",
                inputs.context(seed, step)
            );
        }
    }
    (STEPS_PER_SESSION, compared)
}

#[test]
fn workspace_after_edits_is_like_a_fresh_one() {
    run_sessions(workspace_session);
}

/// Sends a message and returns the outgoing ones.
fn send(handler: &mut LspHandler, message: &Value) -> Vec<Value> {
    serde_json::from_str(&handler.handle_message(&message.to_string())).unwrap()
}

/// Sends a notification and returns the diagnostics it published, by URI.
fn notify(handler: &mut LspHandler, method: &str, params: &Value) -> BTreeMap<String, Value> {
    send(
        handler,
        &json!({"jsonrpc": "2.0", "method": method, "params": params}),
    )
    .into_iter()
    .map(|message| {
        assert_eq!(message["method"], "textDocument/publishDiagnostics");
        let params = &message["params"];
        let uri = params["uri"].as_str().unwrap().to_string();
        (uri, params["diagnostics"].clone())
    })
    .collect()
}

fn did_open(
    handler: &mut LspHandler,
    uri: &str,
    version: i32,
    text: &str,
) -> BTreeMap<String, Value> {
    notify(
        handler,
        "textDocument/didOpen",
        &json!({"textDocument": {"uri": uri, "languageId": "sql", "version": version, "text": text}}),
    )
}

/// The responses to requests at the byte `offset` of the document at `uri`.
fn responses(handler: &mut LspHandler, uri: &str, text: &str, offset: usize) -> Vec<Value> {
    let line_start = text[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    let position = json!({
        "line": text[..offset].matches('\n').count(),
        "character": text[line_start..offset].encode_utf16().count(),
    });
    ["hover", "completion", "definition", "codeAction"]
        .into_iter()
        .flat_map(|method| {
            let params = json!({
                "textDocument": {"uri": uri},
                "position": position,
                "range": {"start": position, "end": position},
                "context": {"diagnostics": []}
            });
            let method = format!("textDocument/{method}");
            send(
                handler,
                &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
            )
        })
        .collect()
}

fn language_server_session(pool: &Pool, seed: u64) -> (usize, usize) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let statements = pool.statements(&mut rng);
    let mut inputs = Inputs::default();
    let mut edited = LspHandler::new();
    let mut compared = 0;
    for step in 0..STEPS_PER_SESSION {
        let uris = ["file:///a%20b.sql", "untitled:Untitled-1"];
        // Versions that repeat, go back or are negative.
        let version = i32::try_from(rng.below(6)).unwrap() - 2;
        let published = match inputs.step(&mut rng, uris, pool, statements) {
            // Also of a document that isn't open, or that is open already.
            Step::Insert(uri) if rng.one_in(6) => {
                did_open(&mut edited, uri, version, &inputs.files[uri])
            }
            Step::Insert(uri) => {
                // The last change has the text.
                let mut changes = vec![json!({"text": inputs.files[uri]})];
                if rng.one_in(6) {
                    changes.insert(0, json!({"text": rng.text(statements)}));
                }
                notify(
                    &mut edited,
                    "textDocument/didChange",
                    &json!({
                        "textDocument": {"uri": uri, "version": version},
                        "contentChanges": changes
                    }),
                )
            }
            Step::Remove(uri) => {
                for _ in 0..=rng.below(2) {
                    let closed = notify(
                        &mut edited,
                        "textDocument/didClose",
                        &json!({"textDocument": {"uri": uri}}),
                    );
                    assert_eq!(closed, BTreeMap::from([(uri.to_string(), json!([]))]));
                }
                continue;
            }
            Step::Schema(Some(schema)) => notify(
                &mut edited,
                "pgls/setSchema",
                &json!({"schema": pool.schemas[schema]}),
            ),
            Step::Schema(None) => notify(&mut edited, "pgls/clearSchema", &json!({})),
            Step::Configure(configuration) => notify(
                &mut edited,
                "workspace/didChangeConfiguration",
                &json!({"settings": configurations()[configuration]}),
            ),
            // The language server doesn't format.
            Step::Format(_) => continue,
        };

        let mut fresh = LspHandler::new();
        notify(
            &mut fresh,
            "workspace/didChangeConfiguration",
            &json!({"settings": configurations()[inputs.configuration]}),
        );
        if let Some(schema) = inputs.schema {
            notify(
                &mut fresh,
                "pgls/setSchema",
                &json!({"schema": pool.schemas[schema]}),
            );
        }
        for (uri, text) in &inputs.files {
            let expected = did_open(&mut fresh, uri, version, text);
            if let Some(diagnostics) = published.get(*uri) {
                compared += 1;
                assert_eq!(
                    Some(diagnostics),
                    expected.get(*uri),
                    "{uri}, {}",
                    inputs.context(seed, step)
                );
            }
            let offset = rng.offset(text);
            let expected = responses(&mut fresh, uri, text, offset);
            compared += expected.len();
            assert_eq!(
                responses(&mut edited, uri, text, offset),
                expected,
                "{uri} at {offset}, {}",
                inputs.context(seed, step)
            );
        }
    }
    (STEPS_PER_SESSION, compared)
}

#[test]
fn language_server_after_edits_is_like_a_fresh_one() {
    run_sessions(language_server_session);
}
