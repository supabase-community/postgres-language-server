//! A file that is edited keeps its caches, so random sessions check that what the WASM entry
//! points return after each step is what a fresh workspace with the same files, schema and
//! configuration returns: edits of two files, files that are removed and inserted again, a schema
//! that is set and cleared, configurations and formatting between the edits.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeMap;

use pgls_wasm::{LspHandler, Workspace};
use serde_json::{Value, json};

const SESSIONS: u64 = 60;
const STEPS_PER_SESSION: usize = 25;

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

/// The configurations of a session, in the shape of the configuration file. A file over the
/// `maxSize` of the last one has no statements.
fn configurations() -> [Value; 5] {
    [
        json!({}),
        json!({"migrations": {"tool": "dbmate"}}),
        json!({"linter": {"rules": {"banDropColumn": "off"}}}),
        json!({"format": {"keywordCase": "upper"}}),
        json!({"files": {"maxSize": 150}}),
    ]
}

/// A schema with the table `users (id integer, email text, name text)`.
fn schema() -> String {
    let columns: Vec<Value> = [
        ("id", 23, "integer"),
        ("email", 25, "text"),
        ("name", 25, "text"),
    ]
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

/// A small deterministic random number generator (xorshift), so that a failure reproduces.
struct Rng(u64);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(end).unwrap()).unwrap()
    }

    /// `text` after a random edit of a line or a few characters.
    fn edit(&mut self, text: &str) -> String {
        let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
        let at = self.below(lines.len() + 1);
        let statement = format!("{}\n", STATEMENTS[self.below(STATEMENTS.len())]);
        let mut offset = self.below(text.len() + 1);
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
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
    schema: bool,
    configuration: usize,
}

enum Step {
    Insert(&'static str),
    Remove(&'static str),
    Schema(bool),
    Configure(usize),
    /// Formats the file with options, which only apply to this call.
    Format(&'static str),
}

impl Inputs {
    /// Picks the next step and applies it to the inputs. Most steps are edits.
    fn step(&mut self, rng: &mut Rng, paths: [&'static str; 2]) -> Step {
        let path = paths[rng.below(2)];
        match rng.below(16) {
            0 if self.files.contains_key(path) => {
                self.files.remove(path);
                Step::Remove(path)
            }
            1 | 2 => {
                self.schema = !self.schema;
                Step::Schema(self.schema)
            }
            3 => {
                self.configuration = rng.below(configurations().len());
                Step::Configure(self.configuration)
            }
            4 | 5 if self.files.contains_key(path) => Step::Format(path),
            _ => {
                let text = self.files.entry(path).or_default();
                *text = rng.edit(text);
                Step::Insert(path)
            }
        }
    }
}

fn configured(configuration: usize) -> String {
    configurations()[configuration].to_string()
}

/// What the Workspace API returns for the files of `inputs`.
fn reads(workspace: &Workspace, inputs: &Inputs) -> Vec<String> {
    inputs
        .files
        .keys()
        .flat_map(|path| {
            [
                format!("{:?}", workspace.lint(path).unwrap()),
                format!("{:?}", workspace.format(path, "").unwrap()),
                // The analysis that formatting kept.
                format!("{:?}", workspace.lint(path).unwrap()),
            ]
        })
        .collect()
}

#[test]
fn workspace_after_edits_is_like_a_fresh_one() {
    for seed in 1..=SESSIONS {
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
        let mut inputs = Inputs::default();
        let mut edited = Workspace::new();
        for step in 0..STEPS_PER_SESSION {
            match inputs.step(&mut rng, ["/a.sql", "/b.sql"]) {
                Step::Insert(path) => edited.insert_file(path, &inputs.files[path]),
                Step::Remove(path) => {
                    edited.remove_file(path);
                    assert!(edited.lint(path).is_err());
                }
                Step::Schema(true) => edited.set_schema(&schema()).unwrap(),
                Step::Schema(false) => edited.clear_schema(),
                Step::Configure(configuration) => {
                    edited.configure(&configured(configuration)).unwrap();
                }
                Step::Format(path) => {
                    edited
                        .format(path, r#"{"keywordCase":"upper","indentSize":7}"#)
                        .unwrap();
                }
            }

            let mut fresh = Workspace::new();
            fresh.configure(&configured(inputs.configuration)).unwrap();
            if inputs.schema {
                fresh.set_schema(&schema()).unwrap();
            }
            for (path, text) in &inputs.files {
                fresh.insert_file(path, text);
            }
            assert_eq!(
                reads(&edited, &inputs),
                reads(&fresh, &inputs),
                "seed {seed}, step {step}: {inputs:#?}"
            );
        }
    }
}

/// Sends a notification and returns the diagnostics it published, by URI.
fn notify(handler: &mut LspHandler, method: &str, params: &Value) -> BTreeMap<String, Value> {
    let message = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
    let outgoing: Vec<Value> = serde_json::from_str(&handler.handle_message(&message)).unwrap();
    outgoing
        .into_iter()
        .map(|message| {
            assert_eq!(message["method"], "textDocument/publishDiagnostics");
            let params = &message["params"];
            let uri = params["uri"].as_str().unwrap().to_string();
            (uri, params["diagnostics"].clone())
        })
        .collect()
}

fn did_open(handler: &mut LspHandler, uri: &str, text: &str) -> BTreeMap<String, Value> {
    notify(
        handler,
        "textDocument/didOpen",
        &json!({"textDocument": {"uri": uri, "languageId": "sql", "version": 1, "text": text}}),
    )
}

#[test]
fn language_server_after_edits_is_like_a_fresh_one() {
    for seed in 1..=SESSIONS {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut inputs = Inputs::default();
        let mut edited = LspHandler::new();
        let mut open: Vec<&str> = Vec::new();
        for step in 0..STEPS_PER_SESSION {
            let uris = ["file:///a%20b.sql", "untitled:Untitled-1"];
            let published = match inputs.step(&mut rng, uris) {
                Step::Insert(uri) if open.contains(&uri) => notify(
                    &mut edited,
                    "textDocument/didChange",
                    &json!({
                        "textDocument": {"uri": uri, "version": step + 2},
                        "contentChanges": [{"text": inputs.files[uri]}]
                    }),
                ),
                Step::Insert(uri) => {
                    open.push(uri);
                    did_open(&mut edited, uri, &inputs.files[uri])
                }
                Step::Remove(uri) => {
                    open.retain(|other| *other != uri);
                    let closed = notify(
                        &mut edited,
                        "textDocument/didClose",
                        &json!({"textDocument": {"uri": uri}}),
                    );
                    assert_eq!(closed, BTreeMap::from([(uri.to_string(), json!([]))]));
                    continue;
                }
                Step::Schema(true) => {
                    notify(&mut edited, "pgls/setSchema", &json!({"schema": schema()}))
                }
                Step::Schema(false) => notify(&mut edited, "pgls/clearSchema", &json!({})),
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
            if inputs.schema {
                notify(&mut fresh, "pgls/setSchema", &json!({"schema": schema()}));
            }
            for (uri, diagnostics) in published {
                let expected = did_open(&mut fresh, &uri, &inputs.files[uri.as_str()]);
                assert_eq!(
                    Some(&diagnostics),
                    expected.get(&uri),
                    "seed {seed}, step {step}, {uri}: {inputs:#?}"
                );
            }
        }
    }
}
