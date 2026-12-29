//! A simulated editor that drives the language server through sessions: the session model and
//! its checks, shared by the proptest simulation (`tests/simulation.rs`) and the `lsp_sessions`
//! fuzz target.
//!
//! A session is a list of the editor's actions: it opens, edits, replaces, saves and closes
//! documents, sends requests and cancels some of them, waits, and changes the settings that
//! switch the server's paths ([`Setting`]). With a database, it also breaks the database and
//! repairs it. The session also seeds random pauses
//! of the client before it reads the server's messages ([`ReadPauses`]). The orders of the
//! session's own events are explored by the scheduler's tests; this one checks the shell around
//! them: the transport, the blocking pool and a slow client. [`Session::generate`] reads a
//! session from bytes, so that proptest ([`Simulation::run_random`]) and libFuzzer can both
//! generate and shrink one. The actions are interpreted leniently, so that any list is a session:
//! an action picks its document by index modulo the open ones, and is skipped if there is none.
//!
//! The server runs in process on a multi-threaded runtime, with short debounces and backoffs, on
//! the real clock. The client talks to it through tower-lsp's transport over in-memory pipes, as
//! an editor does over stdio: it sends its messages without waiting for their handlers, also
//! hundreds in one write ([`Action::Burst`]), and the transport handles several at once
//! ([`Session::SLOTS`]). Still every request sees the changes sent before it. The client pauses before it reads the server's messages, like a slow editor, so the
//! pipe fills and the server's writes wait. The server's messages are read
//! after every action, in the order the server sent them, and checked:
//! - every request answers within [`REQUEST_TIMEOUT`], with a result for the text the client had
//!   when it sent the request or, if it was cancelled or out of range, an error, or
//!   `ContentModified` if the client changed or closed the document since;
//! - nothing panics, counted with a panic hook, including the panics the server catches;
//! - every range and position of a response, and of the published diagnostics, is valid in the
//!   client's text of the version it is for, with lines split as LSP splits them;
//! - the diagnostics of a document never go back to an older version, and nothing is published
//!   for a document after the server published its close.
//!
//! At the end, and at the session's [`Action::Settle`]s, the database is repaired, the failures
//! so far return and their backoffs expire, every request answers, and the session waits until
//! the server is idle ([`Activity::wait_until_idle`]). Then the last diagnostics of every closed document cleared
//! them, and the last diagnostics of every open document are for its current version and equal
//! those of a fresh server that opens the current texts.
//!
//! The database faults use the real test database: a closed port refuses the connection, a role
//! that may not read `pg_proc` fails the snapshot with 42501, and `pg_terminate_backend` kills
//! the server's connections, which then come back.
//!
//! `PROPTEST_CASES` sets the number of sessions of [`Simulation::run_random`].
//! A failure prints `SIMULATION_SESSION=<hex>`, which runs that session alone:
//! `SIMULATION_SESSION=<hex> cargo test -p pgls_lsp --test simulation -- --exact simulated_sessions`.

#![allow(
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data, and the session's indices are taken modulo the lengths"
)]

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use arbitrary::Unstructured;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::inlay_hints::ParameterNameHints;
use pgls_configuration::templating::Template;
use pgls_configuration::{Merge, PartialConfiguration};
use pgls_fs::MemoryFileSystem;
use pgls_workspace::DynRef;
use pgls_workspace::workspace::server::{BackoffDurations, WorkspaceServer};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, FileFailurePersistence, TestCaseError, TestError, TestRunner};
use serde::Serialize;
use serde_json::{Value, from_value, json};
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{Connection as _, Executor, PgPool};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tower_lsp_server::jsonrpc::{self, ErrorCode, Id, Response};
use tower_lsp_server::ls_types::{
    CodeActionContext, CodeActionOrCommand, CodeActionParams, CompletionParams, CompletionResponse,
    CompletionTextEdit, Diagnostic, DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, FileChangeType, FileEvent, FormattingOptions, Hover, HoverParams,
    InlayHint, InlayHintParams, PartialResultParams, Position, PublishDiagnosticsParams, Range,
    SemanticTokensParams, SemanticTokensRangeParams, SemanticTokensRangeResult,
    SemanticTokensResult, TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, TextEdit, Uri, VersionedTextDocumentIdentifier,
    WorkDoneProgressParams,
};

use super::Server;
use crate::server::MESSAGES_CONCURRENT_MAX;
use crate::{Activity, DebounceDurations, ServerFactory};

/// The longest session.
const ACTIONS_MAX: usize = 60;

/// The bytes that [`Session::generate`] reads the session's own fields from, before its actions.
const HEADER_BYTES: usize = 16;

/// The bytes that [`Session::generate`] reads each action from, more than any action needs. No
/// action reads the bytes of another, so proptest shrinks a failing session by dropping one action
/// or simplifying one, and the others stay as they were.
const ACTION_BYTES: usize = 16;

/// The environment variable with a session's bytes in hex, which [`Simulation::run_random`] then
/// runs alone. A failure prints it.
const SESSION_VARIABLE: &str = "SIMULATION_SESSION";

/// How long proptest shrinks a failing session at most, in milliseconds. Each try runs a session.
const SHRINK_MILLIS: u32 = 120_000;

/// The number of documents a session uses.
pub(super) const DOCUMENTS: usize = 3;

/// How long a request may take on the real clock. A request that waits for something that never
/// happens takes all of it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the end of a session waits until the server is idle, and then for the diagnostics it
/// published.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// The debounces of the server, short so that they fire during a session.
const DEBOUNCE: Duration = Duration::from_millis(5);

/// The backoffs of the workspace, short so that a session sees them start and expire.
const BACKOFF: BackoffDurations = BackoffDurations {
    initial: Duration::from_millis(20),
    max: Duration::from_millis(80),
    refused: Duration::from_millis(20),
    look: Duration::from_millis(20),
};

/// The longest wait of a session.
const WAIT_MILLIS_MAX: u64 = 50;

/// The server's messages a session reads after each action at most. The server publishes the
/// diagnostics of every document at most a few times per action, so this is never reached;
/// a full channel would stop the client's reading until the session reads it.
const MESSAGES_BUFFERED_MAX: usize = 1024;

/// The bytes the pipe from the server to the client buffers. A client that pauses its reading
/// fills it with a message or two, and then the server's writes wait, as a slow editor's do.
const SERVER_PIPE_BYTES: usize = 1024;

/// The bytes the pipe from the client to the server buffers, more than a session sends, so that
/// the client never waits for the server to read.
const CLIENT_PIPE_BYTES: usize = 1 << 20;

/// The bytes the client reads at once at most.
const READ_BYTES: usize = 64 * 1024;

/// The statements the texts are made of: valid and broken ones, multi-byte characters, `\r\n`,
/// COPY data. Its rows read as statements once the `\.` no longer ends them, so that an edit after
/// the `\.` can start or end the data of a COPY more than two statements before it. `with x` is
/// an incomplete WITH after `-select`, but not after `select`, so its errors depend on the text
/// before it. The two-edit search of the splitter (`tests/split_edited.rs`) edits them too.
pub const STATEMENTS: &[&str] = &[
    "select 1;\n",
    "select a, b from t where a = 1;\n",
    "create table t (id int primary key, name text);\n",
    "alter table t add column c text;\n",
    "insert into t values (1, 'ü€');\n",
    "-- a comment with 😀\n",
    "select * from t;\r\n",
    "selec 1;\n",
    "create function f() returns int language plpgsql as $$ begin return 1; end $$;\n",
    "select 'unterminated\n",
    "/* a block\n comment */\n",
    "update t set name = 'x' where id = 1;\n",
    "drop table t;\n",
    "with x as (select 1) select * from x;\n",
    "create index on t (name);\n",
    "select\n  1\n;\n",
    "select relname from pg_class where relkind = 'r';\n",
    "copy t from stdin;\n1\tx\nselect 1;\nselect 2;\n\\.\n",
    "-select with x\n",
];

/// What edits insert: pieces of statements, multi-byte characters, line breaks.
pub const SNIPPETS: &[&str] = &[
    "", " ", ";", "\n", "\r\n", "\r", "(", ")", "'", "$$", "é", "😀", "select", " from t", "1",
    ",", "--", "/*", "*/", "table",
];

/// What edits insert too: the placeholders of the template syntaxes, see [`Setting::Template`].
const PLACEHOLDERS: &[&str] = &["%s", "%[1]d", "%%", "{}", "{0}", "{name}", "{{"];

/// The panics of this test binary so far, see [`Simulation::count_panics`].
static PANICS: AtomicUsize = AtomicUsize::new(0);

/// Whether the panic hook stays quiet: while proptest shrinks a failure, whose panics are
/// printed once, see [`Simulation::count_panics`].
static QUIET: AtomicBool = AtomicBool::new(false);

/// A text as the client sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct ClientText(pub(super) String);

impl ClientText {
    /// The byte offset of the character at `chars`, or of the end. An offset between `\r` and
    /// `\n` moves before the `\r`, since no LSP position is between them.
    fn byte_offset(&self, chars: usize) -> usize {
        let byte = self
            .0
            .char_indices()
            .nth(chars)
            .map_or(self.0.len(), |(byte, _)| byte);
        let bytes = self.0.as_bytes();
        if byte > 0 && bytes[byte - 1] == b'\r' && bytes.get(byte) == Some(&b'\n') {
            byte - 1
        } else {
            byte
        }
    }

    fn char_count(&self) -> usize {
        self.0.chars().count()
    }

    /// The lines as LSP splits them, at `\r\n`, `\n` and `\r`, without the line breaks.
    fn lines(&self) -> Vec<&str> {
        let mut lines = Vec::new();
        let mut rest = self.0.as_str();
        while let Some(end) = rest.find(['\r', '\n']) {
            lines.push(&rest[..end]);
            let break_len = if rest[end..].starts_with("\r\n") {
                2
            } else {
                1
            };
            rest = &rest[end + break_len..];
        }
        lines.push(rest);
        lines
    }

    /// The UTF-16 position of the byte at `byte`.
    fn position(&self, byte: usize) -> Position {
        let before = ClientText(self.0[..byte].to_string());
        let lines = before.lines();
        let last = lines.last().copied().unwrap_or_default();
        Position::new(
            u32::try_from(lines.len() - 1).unwrap(),
            u32::try_from(last.encode_utf16().count()).unwrap(),
        )
    }

    /// Whether `position` is in the text and not inside a surrogate pair.
    fn is_valid(&self, position: Position) -> bool {
        let lines = self.lines();
        let Some(line) = lines.get(position.line as usize) else {
            return false;
        };
        let units: Vec<u16> = line.encode_utf16().collect();
        let character = position.character as usize;
        character <= units.len()
            && (character == 0
                || character == units.len()
                || !(0xD800..0xDC00).contains(&units[character - 1]))
    }

    /// Panics unless `range` is a valid range in the text.
    fn check(&self, range: Range, what: &str) {
        assert!(
            self.is_valid(range.start)
                && self.is_valid(range.end)
                && (range.start.line, range.start.character)
                    <= (range.end.line, range.end.character),
            "{what}: {range:?} is not a valid range in {:?}",
            self.0
        );
    }

    /// Replaces `length` characters at the character `start`, modulo the length of the text plus
    /// one, with `insert`, and returns the range it replaced and the new text.
    pub(super) fn edit(&self, start: usize, length: usize, insert: &str) -> (Range, ClientText) {
        let chars = self.char_count();
        let start = start % (chars + 1);
        let end = (start + length).min(chars);
        let (start, end) = (self.byte_offset(start), self.byte_offset(end));
        let range = Range::new(self.position(start), self.position(end));
        let mut text = self.0.clone();
        text.replace_range(start..end, insert);
        (range, ClientText(text))
    }
}

/// A request of the client.
#[derive(Clone, Copy, Debug)]
pub(super) enum RequestKind {
    Hover,
    Completion,
    CodeAction,
    SemanticTokens,
    SemanticTokensRange,
    InlayHints,
    Formatting,
}

impl RequestKind {
    const ALL: [RequestKind; 7] = [
        Self::Hover,
        Self::Completion,
        Self::CodeAction,
        Self::SemanticTokens,
        Self::SemanticTokensRange,
        Self::InlayHints,
        Self::Formatting,
    ];

    fn method(self) -> &'static str {
        match self {
            Self::Hover => "textDocument/hover",
            Self::Completion => "textDocument/completion",
            Self::CodeAction => "textDocument/codeAction",
            Self::SemanticTokens => "textDocument/semanticTokens/full",
            Self::SemanticTokensRange => "textDocument/semanticTokens/range",
            Self::InlayHints => "textDocument/inlayHint",
            Self::Formatting => "textDocument/formatting",
        }
    }

    /// The parameters of the request on `uri`, at `position`, in a text that ends at `end`.
    fn params(self, uri: Uri, position: Position, end: Position) -> Value {
        let text_document = TextDocumentIdentifier { uri };
        let whole = Range::new(Position::new(0, 0), end);
        let at = TextDocumentPositionParams {
            text_document: text_document.clone(),
            position,
        };
        let work_done_progress_params = WorkDoneProgressParams::default();
        let partial_result_params = PartialResultParams::default();
        match self {
            Self::Hover => json!(HoverParams {
                text_document_position_params: at,
                work_done_progress_params,
            }),
            Self::Completion => json!(CompletionParams {
                text_document_position: at,
                work_done_progress_params,
                partial_result_params,
                context: None,
            }),
            Self::CodeAction => json!(CodeActionParams {
                text_document,
                range: Range::new(position, position),
                context: CodeActionContext::default(),
                work_done_progress_params,
                partial_result_params,
            }),
            Self::SemanticTokens => json!(SemanticTokensParams {
                text_document,
                work_done_progress_params,
                partial_result_params,
            }),
            Self::SemanticTokensRange => json!(SemanticTokensRangeParams {
                text_document,
                range: Range::new(Position::new(0, 0), position),
                work_done_progress_params,
                partial_result_params,
            }),
            Self::InlayHints => json!(InlayHintParams {
                text_document,
                range: whole,
                work_done_progress_params,
            }),
            Self::Formatting => json!(DocumentFormattingParams {
                text_document,
                options: FormattingOptions {
                    tab_size: 2,
                    insert_spaces: true,
                    ..FormattingOptions::default()
                },
                work_done_progress_params,
            }),
        }
    }

    /// Panics unless every range and position in `result` is valid in `text`.
    fn check(self, result: Value, text: &ClientText, uri: &Uri) {
        if result.is_null() {
            return;
        }
        let what = self.method();
        match self {
            Self::Hover => {
                let hover: Hover = from_value(result).unwrap();
                if let Some(range) = hover.range {
                    text.check(range, what);
                }
            }
            Self::Completion => {
                let items = match from_value(result).unwrap() {
                    CompletionResponse::Array(items) => items,
                    CompletionResponse::List(list) => list.items,
                };
                for item in items {
                    match item.text_edit {
                        Some(CompletionTextEdit::Edit(edit)) => text.check(edit.range, what),
                        Some(CompletionTextEdit::InsertAndReplace(edit)) => {
                            text.check(edit.insert, what);
                            text.check(edit.replace, what);
                        }
                        None => {}
                    }
                    for edit in item.additional_text_edits.unwrap_or_default() {
                        text.check(edit.range, what);
                    }
                }
            }
            Self::CodeAction => {
                let actions: Vec<CodeActionOrCommand> = from_value(result).unwrap();
                for action in actions {
                    let CodeActionOrCommand::CodeAction(action) = action else {
                        continue;
                    };
                    let changes = action.edit.and_then(|edit| edit.changes);
                    for (edited, edits) in changes.unwrap_or_default() {
                        assert_eq!(&edited, uri, "{what}: an edit of another document");
                        for edit in edits {
                            text.check(edit.range, what);
                        }
                    }
                }
            }
            Self::SemanticTokens => {
                let SemanticTokensResult::Tokens(tokens) = from_value(result).unwrap() else {
                    panic!("{what}: the server answered with partial tokens");
                };
                Self::check_tokens(&tokens.data, text);
            }
            Self::SemanticTokensRange => {
                let SemanticTokensRangeResult::Tokens(tokens) = from_value(result).unwrap() else {
                    panic!("{what}: the server answered with partial tokens");
                };
                Self::check_tokens(&tokens.data, text);
            }
            Self::InlayHints => {
                let hints: Vec<InlayHint> = from_value(result).unwrap();
                for hint in hints {
                    text.check(Range::new(hint.position, hint.position), what);
                }
            }
            Self::Formatting => {
                let edits: Vec<TextEdit> = from_value(result).unwrap();
                for edit in edits {
                    text.check(edit.range, what);
                }
            }
        }
    }

    /// Panics unless every token is on one line of `text`.
    fn check_tokens(tokens: &[tower_lsp_server::ls_types::SemanticToken], text: &ClientText) {
        let (mut line, mut start) = (0, 0);
        for token in tokens {
            if token.delta_line > 0 {
                line += token.delta_line;
                start = token.delta_start;
            } else {
                start += token.delta_start;
            }
            text.check(
                Range::new(
                    Position::new(line, start),
                    Position::new(line, start + token.length),
                ),
                "semantic token",
            );
        }
    }
}

/// What the session does to the database.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DatabaseFault {
    /// The test database, as the configuration file says.
    #[default]
    None,
    /// A port nobody listens on, which refuses the connection.
    Refused,
    /// The test database as `test_login`, which may not read `pg_proc`, so the snapshot fails
    /// with 42501 on a working connection.
    PermissionDenied,
}

/// A setting of the configuration that the client overrides. Each switches a path of the server:
/// a feature on or off, or the way it reads or writes the documents. A session that kept the
/// defaults never formatted a document (#1735).
#[derive(Clone, Copy, Debug)]
pub(super) enum Setting {
    Linter(bool),
    Formatter(bool),
    /// Whether the formatter leaves the bodies of functions as written.
    SkipFnBodies(bool),
    Typecheck(bool),
    InlayHints(bool),
    ParameterNames(ParameterNameHints),
    SemanticTokens(bool),
    /// The template syntax of every document. Edits insert the [`PLACEHOLDERS`] of each.
    Template(Template),
}

impl Setting {
    /// The weights of the settings, in the order of the variants. The linter as often as the
    /// others together: its changes rerun the analysis of every document.
    const WEIGHTS: [u32; 8] = [7, 1, 1, 1, 1, 1, 1, 1];

    fn generate(u: &mut Unstructured) -> arbitrary::Result<Setting> {
        let kind = Action::weighted(u, &Self::WEIGHTS)?;
        Self::generate_kind(u, kind)
    }

    /// A value of every setting, read from `seed`: the settings a session starts with, so that
    /// every value is as likely as the defaults from the first action on.
    fn initial(seed: u64) -> Vec<Setting> {
        let bytes = seed.to_le_bytes();
        let mut u = Unstructured::new(&bytes);
        (0..Self::WEIGHTS.len())
            .map(|kind| Self::generate_kind(&mut u, kind))
            .collect::<arbitrary::Result<_>>()
            .unwrap_or_default()
    }

    /// A setting of the `kind`th variant.
    fn generate_kind(u: &mut Unstructured, kind: usize) -> arbitrary::Result<Setting> {
        Ok(match kind {
            0 => Setting::Linter(u.arbitrary()?),
            1 => Setting::Formatter(u.arbitrary()?),
            2 => Setting::SkipFnBodies(u.arbitrary()?),
            3 => Setting::Typecheck(u.arbitrary()?),
            4 => Setting::InlayHints(u.arbitrary()?),
            5 => Setting::ParameterNames(*u.choose(&[
                ParameterNameHints::All,
                ParameterNameHints::Literals,
                ParameterNameHints::None,
            ])?),
            6 => Setting::SemanticTokens(u.arbitrary()?),
            _ => Setting::Template(*u.choose(&[
                Template::None,
                Template::GoPrintf,
                Template::RustFmt,
            ])?),
        })
    }

    /// The section and the key of the setting in the configuration, and its value.
    fn entry(self) -> (&'static str, &'static str, Value) {
        match self {
            Self::Linter(enabled) => ("linter", "enabled", json!(enabled)),
            Self::Formatter(enabled) => ("format", "enabled", json!(enabled)),
            Self::SkipFnBodies(skip) => ("format", "skipFnBodies", json!(skip)),
            Self::Typecheck(enabled) => ("typecheck", "enabled", json!(enabled)),
            Self::InlayHints(enabled) => ("inlayHints", "enabled", json!(enabled)),
            Self::ParameterNames(names) => ("inlayHints", "parameterNames", json!(names)),
            Self::SemanticTokens(enabled) => ("semanticTokens", "enabled", json!(enabled)),
            Self::Template(syntax) => ("templating", "syntax", json!(syntax)),
        }
    }
}

/// What the editor does. `document` picks one of the open documents, modulo their number, and
/// `start`, `end` and `at` pick characters modulo the length of its text.
#[derive(Clone, Debug)]
pub(super) enum Action {
    /// Opens the document `slot` modulo [`DOCUMENTS`], unless it is open.
    Open {
        slot: usize,
        text: String,
    },
    /// Replaces the `length` characters at `start`, as typing does.
    Edit {
        document: usize,
        start: usize,
        length: usize,
        text: String,
    },
    Replace {
        document: usize,
        text: String,
    },
    /// An edit at a position after the end of the text, which the client then replaces with the
    /// text it has.
    EditOutOfRange {
        document: usize,
        line: u32,
        character: u32,
    },
    /// Saves a document, which lets its database be tried again if it was missing.
    Save {
        document: usize,
    },
    Close {
        document: usize,
    },
    /// A request at the character `at`, or after the end of the text. Unless the client waits for
    /// its response, the next actions overtake it.
    Request {
        document: usize,
        request: RequestKind,
        at: usize,
        out_of_range: bool,
        cancel: bool,
        wait: bool,
    },
    Wait {
        millis: u64,
    },
    /// Sets one of the configuration overrides of the client.
    Configure(Setting),
    /// Tells the server that the configuration file changed.
    ReloadConfiguration,
    /// Sends `messages` edits, with a request after some of them, and then a request that no edit
    /// follows, all in one write: the server gets them faster than it handles them.
    Burst {
        document: usize,
        seed: u64,
        messages: usize,
    },
    /// Checks the server as the end of the session does, see [`Simulation::settle`].
    Settle,
    /// Points the server at a database with the fault, through the client's overrides.
    SetDatabase(DatabaseFault),
    /// Kills the connections to the test database, which the server opens again.
    TerminateBackends,
}

impl Action {
    /// The actions without a database and their weights, see [`Action::generate`]. Waits,
    /// configuration changes and settles are frequent: the server's concurrent work interleaves
    /// at them, and a settle checks the result before later actions replace it.
    const EDITOR_WEIGHTS: [u32; 12] = [3, 8, 1, 1, 1, 1, 6, 4, 6, 2, 1, 2];

    /// The most characters an edit replaces.
    const EDIT_LENGTH_MAX: usize = 4;

    /// The most edits of a burst: more than tokio lets a task do before it has to yield, and than
    /// the transport queues.
    const BURST_MESSAGES_MAX: usize = 300;

    /// The weight of the database faults against all of [`Action::EDITOR_WEIGHTS`].
    const DATABASE_WEIGHTS: [u32; 3] = [20, 2, 1];

    /// A text of up to four statements.
    fn text(u: &mut Unstructured) -> arbitrary::Result<String> {
        let statements = u.int_in_range(0..=4)?;
        let mut text = String::new();
        for _ in 0..statements {
            text.push_str(u.choose(STATEMENTS)?);
        }
        Ok(text)
    }

    /// What an edit inserts: a snippet three times as often as a statement or a placeholder.
    fn snippet(u: &mut Unstructured) -> arbitrary::Result<String> {
        let choices = match Self::weighted(u, &[3, 1, 1])? {
            0 => SNIPPETS,
            1 => STATEMENTS,
            _ => PLACEHOLDERS,
        };
        Ok(u.choose(choices)?.to_string())
    }

    /// The index of a choice with the given weights.
    fn weighted(u: &mut Unstructured, weights: &[u32]) -> arbitrary::Result<usize> {
        let mut pick = u.int_in_range(0..=weights.iter().sum::<u32>() - 1)?;
        for (index, &weight) in weights.iter().enumerate() {
            if pick < weight {
                return Ok(index);
            }
            pick -= weight;
        }
        Err(arbitrary::Error::IncorrectFormat)
    }

    /// The next action of a session, with the database faults if `database`.
    fn generate(u: &mut Unstructured, database: bool) -> arbitrary::Result<Action> {
        if database {
            match Self::weighted(u, &Self::DATABASE_WEIGHTS)? {
                0 => {}
                1 => {
                    return Ok(Action::SetDatabase(*u.choose(&[
                        DatabaseFault::None,
                        DatabaseFault::Refused,
                        DatabaseFault::PermissionDenied,
                    ])?));
                }
                _ => return Ok(Action::TerminateBackends),
            }
        }
        let index = |u: &mut Unstructured| u.int_in_range(0..=DOCUMENTS * 4 - 1);
        let character = |u: &mut Unstructured| u.arbitrary::<u16>().map(usize::from);
        Ok(match Self::weighted(u, &Self::EDITOR_WEIGHTS)? {
            0 => Action::Open {
                slot: index(u)?,
                text: Self::text(u)?,
            },
            1 => Action::Edit {
                document: index(u)?,
                start: character(u)?,
                length: u.int_in_range(0..=Self::EDIT_LENGTH_MAX)?,
                text: Self::snippet(u)?,
            },
            2 => Action::Replace {
                document: index(u)?,
                text: Self::text(u)?,
            },
            3 => Action::EditOutOfRange {
                document: index(u)?,
                line: u.int_in_range(0..=3)?,
                character: u.int_in_range(0..=199)?,
            },
            4 => Action::Save {
                document: index(u)?,
            },
            5 => Action::Close {
                document: index(u)?,
            },
            6 => Action::Request {
                document: index(u)?,
                request: *u.choose(&RequestKind::ALL)?,
                at: character(u)?,
                // Empty data reads as `true`, so the rare case is the negation.
                out_of_range: !u.ratio(9, 10)?,
                cancel: !u.ratio(4, 5)?,
                wait: u.ratio(1, 2)?,
            },
            7 => Action::Wait {
                millis: u.int_in_range(0..=WAIT_MILLIS_MAX - 1)?,
            },
            8 => Action::Configure(Setting::generate(u)?),
            9 => Action::ReloadConfiguration,
            10 => Action::Burst {
                document: index(u)?,
                seed: u.arbitrary()?,
                messages: u.int_in_range(1..=Self::BURST_MESSAGES_MAX)?,
            },
            _ => Action::Settle,
        })
    }
}

/// The actions of a session, and the pauses of the client before it reads.
#[derive(Clone, Debug)]
pub struct Session {
    /// The seed of the client's [`ReadPauses`] and of the settings the session starts with
    /// ([`Setting::initial`]).
    seed: u64,
    /// The longest of the client's [`ReadPauses`]; zero without pauses.
    delay_max: Duration,
    /// How many messages the transport handles at once, one of [`Session::SLOTS`].
    slots: usize,
    pub(super) actions: Vec<Action>,
}

impl Session {
    /// The longest pauses of the client's reads that a session picks from. They are around the
    /// debounces and the waits of the session, so that a pause can hold a write of the server
    /// past an action or another debounce.
    const DELAYS_MAX: [Duration; 4] = [
        Duration::ZERO,
        Duration::from_millis(2),
        Duration::from_millis(10),
        Duration::from_millis(50),
    ];

    /// How many messages the transport handles at once: tower-lsp's default, the server's, and far
    /// more, which makes a wrong order likely.
    const SLOTS: [usize; 3] = [4, MESSAGES_CONCURRENT_MAX, 128];

    /// Reads a session from `u`, with the database faults if `database`: the client's pauses
    /// from [`HEADER_BYTES`], then an action from each [`ACTION_BYTES`] until the data ends, at
    /// most [`ACTIONS_MAX`].
    pub fn generate(u: &mut Unstructured, database: bool) -> arbitrary::Result<Session> {
        let mut header = Unstructured::new(u.bytes(HEADER_BYTES.min(u.len()))?);
        let seed = header.arbitrary()?;
        let delay_max = *header.choose(&Self::DELAYS_MAX)?;
        let slots = *header.choose(&Self::SLOTS)?;
        let mut actions = Vec::new();
        while actions.len() < ACTIONS_MAX && !u.is_empty() {
            let mut action = Unstructured::new(u.bytes(ACTION_BYTES.min(u.len()))?);
            actions.push(Action::generate(&mut action, database)?);
        }
        Ok(Session {
            seed,
            delay_max,
            slots,
            actions,
        })
    }

    /// The bytes that [`Session::generate`] reads a session from, as [`Simulation::run_random`]
    /// draws them: uniformly random, a header and up to [`ACTIONS_MAX`] actions.
    fn bytes() -> impl Strategy<Value = Vec<u8>> {
        let actions = prop::collection::vec(any::<[u8; ACTION_BYTES]>(), 0..=ACTIONS_MAX);
        (any::<[u8; HEADER_BYTES]>(), actions).prop_map(|(header, actions)| {
            header
                .into_iter()
                .chain(actions.into_iter().flatten())
                .collect()
        })
    }

    /// `bytes` in hex, as [`SESSION_VARIABLE`] takes them.
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The bytes of `hex`, a value of [`SESSION_VARIABLE`].
    fn from_hex(hex: &str) -> Vec<u8> {
        hex.trim()
            .as_bytes()
            .chunks(2)
            .map(|pair| {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                    .unwrap_or_else(|| panic!("{SESSION_VARIABLE} is not hex: {hex}"))
            })
            .collect()
    }

    /// `count` new random inputs of [`Session::generate`], drawn like those of
    /// [`Simulation::run_random`]: the seeds of the `lsp_sessions` fuzz target.
    pub fn random_inputs(count: usize) -> Vec<Vec<u8>> {
        let mut runner = TestRunner::default();
        let bytes = Self::bytes();
        (0..count)
            .map(|_| bytes.new_tree(&mut runner).unwrap().current())
            .collect()
    }

    fn pauses(&self) -> ReadPauses {
        ReadPauses {
            random: SplitMix64(self.seed),
            max: self.delay_max,
        }
    }
}

/// The random numbers of the simulations.
#[derive(Clone, Debug)]
pub(super) struct SplitMix64(pub(super) u64);

impl SplitMix64 {
    pub(super) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    pub(super) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// The pauses of a slow client before it reads the server's messages: up to `max`, a quarter of
/// the times, from `random`.
struct ReadPauses {
    random: SplitMix64,
    max: Duration,
}

impl ReadPauses {
    async fn pause(&mut self) {
        let x = self.random.next();
        let micros = u64::try_from(self.max.as_micros()).unwrap_or(u64::MAX);
        if x.is_multiple_of(4) && micros > 0 {
            tokio::time::sleep(Duration::from_micros((x >> 2) % micros)).await;
        }
    }
}

/// The test database of a session with a database.
#[derive(Clone)]
pub struct TestDatabase {
    /// The connection options of the test's pool.
    options: PgConnectOptions,
    /// The URL of the test database.
    url: String,
    /// A port nobody listens on.
    closed_port: u16,
}

impl TestDatabase {
    /// The database of `pool`, on the server of `database_url`.
    pub fn new(pool: &PgPool, database_url: &str) -> Self {
        let options = pool.connect_options().as_ref().clone();
        let server = database_url
            .split('?')
            .next()
            .and_then(|url| url.rsplit_once('/'))
            .map(|(server, _)| server)
            .unwrap();
        let url = format!("{server}/{}", options.get_database().unwrap());
        // The port is free once the listener is dropped.
        let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self {
            options,
            url,
            closed_port,
        }
    }

    /// The database section of the configuration file.
    fn configuration(&self) -> PartialDatabaseConfiguration {
        PartialDatabaseConfiguration {
            connection_string: Some(self.url.clone()),
            ..Default::default()
        }
    }

    /// The database section of the overrides for `fault`. A refused connection is retried until
    /// the connection timeout, so it is as short as it gets. The test database keeps the default:
    /// the timeout bounds the wait for a connection of the pool, and the snapshot of a server
    /// that has none yet connects and queues its queries for more than a second on a busy
    /// machine. The fresh server of [`Simulation::finish`] would then check without the database.
    fn overrides(&self, fault: DatabaseFault) -> Option<Value> {
        match fault {
            DatabaseFault::None => None,
            DatabaseFault::Refused => Some(json!({
                "port": self.closed_port,
                "connTimeoutSecs": 1,
            })),
            DatabaseFault::PermissionDenied => Some(json!({
                "connectionString": format!("{}?options[role]=test_login", self.url),
            })),
        }
    }

    /// Kills every other connection to the test database.
    async fn terminate_backends(&self) {
        let mut connection = PgConnection::connect_with(&self.options).await.unwrap();
        connection
            .execute(
                "select pg_terminate_backend(pid) from pg_stat_activity \
                 where datname = current_database() and pid <> pg_backend_pid()",
            )
            .await
            .unwrap();
        connection.close().await.unwrap();
    }
}

/// The overrides the client sets: the settings and the database fault.
#[derive(Clone, Debug, Default)]
struct Overrides {
    /// The sections of the configuration with the settings set so far.
    sections: serde_json::Map<String, Value>,
    database: DatabaseFault,
}

impl Overrides {
    fn set(&mut self, setting: Setting) {
        let (section, key, value) = setting.entry();
        let section = self.sections.entry(section).or_insert_with(|| json!({}));
        section[key] = value;
    }

    /// The parameters of `pgls/set_configuration_overrides`.
    fn params(&self, database: Option<&TestDatabase>) -> Value {
        let mut overrides = self.sections.clone();
        if let Some(db) = database.and_then(|database| database.overrides(self.database)) {
            overrides.insert("db".to_string(), db);
        }
        json!({ "overrides": overrides })
    }
}

/// An open document, as the client sees it.
#[derive(Clone, Debug, Hash)]
pub(super) struct ClientDocument {
    /// The version the client opened the document with. The versions continue over the times a
    /// document is open, so that the client can tell which time diagnostics are for.
    opened_version: i32,
    /// The text of every version since the document was opened, by version. `None` if the
    /// client doesn't know it: after an edit out of range.
    texts: Vec<Option<ClientText>>,
    /// The newest version the server published diagnostics for, and the diagnostics, see
    /// [`ClientDocument::sorted`].
    published: Option<(i32, Vec<String>)>,
}

impl ClientDocument {
    fn new(opened_version: i32, text: String) -> Self {
        Self {
            opened_version,
            texts: vec![Some(ClientText(text))],
            published: None,
        }
    }

    pub(super) fn version(&self) -> i32 {
        self.opened_version + i32::try_from(self.texts.len() - 1).unwrap()
    }

    /// The text of `version`, if the document had it while it was open this time.
    fn text_of(&self, version: i32) -> Option<&Option<ClientText>> {
        usize::try_from(version.checked_sub(self.opened_version)?)
            .ok()
            .and_then(|version| self.texts.get(version))
    }

    pub(super) fn text(&self) -> &ClientText {
        self.texts.last().unwrap().as_ref().unwrap()
    }

    pub(super) fn push(&mut self, text: Option<ClientText>) -> i32 {
        self.texts.push(text);
        self.version()
    }

    /// Checks diagnostics the server published for `version` of document `index`.
    fn check_published(&mut self, index: usize, version: i32, diagnostics: &[Diagnostic]) {
        if let Some((published, _)) = &self.published {
            assert!(
                *published <= version,
                "the diagnostics of version {version} of document {index} came after those of version {published}"
            );
        }
        if let Some(Some(text)) = self.text_of(version) {
            for diagnostic in diagnostics {
                text.check(
                    diagnostic.range,
                    &format!("diagnostic {:?}", diagnostic.message),
                );
            }
        }
        self.published = Some((version, Self::sorted(diagnostics)));
    }

    /// The diagnostics in an order that doesn't depend on the server.
    pub(super) fn sorted(diagnostics: &[Diagnostic]) -> Vec<String> {
        let mut sorted: Vec<String> = diagnostics
            .iter()
            .map(|diagnostic| {
                format!(
                    "{:?} {:?} {:?} {}",
                    diagnostic.range, diagnostic.severity, diagnostic.code, diagnostic.message
                )
            })
            .collect();
        sorted.sort();
        sorted
    }
}

/// A document of the session, which the client may have opened and closed several times.
///
/// The server's notifications are read after the client acted, so they can be about an earlier
/// time the document was open. The server publishes empty diagnostics without a version when it
/// closes a document, which ends that time. A close that a reopen overtook publishes nothing, and
/// the diagnostics of the reopened document end the times before.
///
/// The scheduler's tests know which time a publish is for, and reopen with the same version.
#[derive(Clone, Debug, Default, Hash)]
pub(super) struct DocumentSlot {
    /// The times the document was open that the server may still publish diagnostics for, oldest
    /// first: those the client closed and whose close it hasn't read yet, then the open one.
    pub(super) opened: VecDeque<ClientDocument>,
    /// Whether the last of `opened` is open.
    pub(super) is_open: bool,
    /// How many times the client opened the document; `opened` holds the last of them.
    pub(super) opens: u32,
    /// The version the client opens the document with next.
    next_version: i32,
    /// Whether the last diagnostics the server published for the document were a close's.
    cleared: bool,
}

impl DocumentSlot {
    pub(super) fn open(&self) -> Option<&ClientDocument> {
        self.opened.back().filter(|_| self.is_open)
    }

    pub(super) fn open_mut(&mut self) -> Option<&mut ClientDocument> {
        self.opened.back_mut().filter(|_| self.is_open)
    }

    /// The client opens the document with `text` at `version`.
    pub(super) fn opened(&mut self, version: i32, text: String) {
        self.opened.push_back(ClientDocument::new(version, text));
        self.is_open = true;
        self.opens += 1;
    }

    /// The client closes the document.
    pub(super) fn closed(&mut self) {
        self.next_version = self.open().unwrap().version() + 1;
        self.is_open = false;
    }

    /// The document that `document` picks among the open ones of `slots`.
    pub(super) fn pick(slots: &[DocumentSlot], document: usize) -> Option<usize> {
        let open: Vec<usize> = (0..slots.len())
            .filter(|&index| slots[index].is_open)
            .collect();
        (!open.is_empty()).then(|| open[document % open.len()])
    }

    /// Checks diagnostics the server published for document `index`, and returns the text of
    /// their version. They are for the `open`th time the document was open if the caller knows
    /// that; otherwise their version tells it, and a clear is for the oldest closed time.
    pub(super) fn check_published(
        &mut self,
        index: usize,
        open: Option<u32>,
        params: PublishDiagnosticsParams,
    ) -> Option<&ClientText> {
        let first = self.opens - u32::try_from(self.opened.len()).unwrap() + 1;
        let time = open.map(|open| open.checked_sub(first).map(|time| time as usize));
        match params.version {
            None => {
                assert!(
                    params.diagnostics.is_empty(),
                    "diagnostics without a version: {params:?}"
                );
                let Some(time) = time
                    .unwrap_or(Some(0))
                    .filter(|&time| time + usize::from(self.is_open) < self.opened.len())
                else {
                    panic!("the server closed document {index}, which is open or closed already")
                };
                self.opened.drain(..=time);
                self.cleared = true;
                None
            }
            Some(version) => {
                let had = |document: &ClientDocument| document.text_of(version).is_some();
                let time = match time {
                    Some(time) => time.filter(|&time| self.opened.get(time).is_some_and(had)),
                    None => self.opened.iter().position(had),
                };
                let Some(time) = time else {
                    panic!(
                        "diagnostics of version {version} of document {index}, which is closed or which it never had: {params:?}"
                    );
                };
                self.opened.drain(..time);
                self.cleared = false;
                let document = &mut self.opened[0];
                document.check_published(index, version, &params.diagnostics);
                document.text_of(version)?.as_ref()
            }
        }
    }

    /// Checks, once the server is idle, that the last diagnostics of document `index` cleared
    /// them if it is closed, and if it is open, are for its current version and equal those that
    /// a fresh server published for its text, `expected`, see [`ClientDocument::sorted`].
    pub(super) fn check_settled(&self, index: usize, expected: Option<Vec<String>>) {
        let Some(document) = self.open() else {
            assert!(
                self.opens == 0 || self.cleared,
                "the server didn't clear the diagnostics of the closed document {index}"
            );
            return;
        };
        let version = document.version();
        let Some((published, diagnostics)) = &document.published else {
            panic!("no diagnostics of document {index}");
        };
        assert_eq!(
            *published, version,
            "the last diagnostics of document {index} are for version {published}, not {version}"
        );
        let expected = expected.unwrap_or_else(|| {
            panic!("the fresh server published no diagnostics of document {index}")
        });
        assert_eq!(
            *diagnostics,
            expected,
            "the diagnostics of document {index} differ from a fresh server's for {:?}",
            document.text().0
        );
    }
}

/// A language server behind tower-lsp's transport, and the client that talks to it through
/// in-memory pipes, as an editor does over stdio.
struct Connection {
    /// The client's end of the pipe to the server, shared with `reader`, which answers the
    /// server's requests.
    writer: Arc<Mutex<DuplexStream>>,
    /// The messages of a burst, which [`Connection::end_burst`] sends in one write.
    burst: Option<Vec<u8>>,
    /// The server's responses and notifications that `reader` read, in the order it read them.
    messages: mpsc::Receiver<Value>,
    /// The messages that arrived while the client waited for a response, see
    /// [`Connection::request`].
    received: VecDeque<Value>,
    reader: JoinHandle<()>,
    server: JoinHandle<()>,
    /// What the server is doing.
    activity: Activity,
    /// The notifications sent to the server's handlers, see [`Activity::wait_until_idle`].
    notifications_sent: u64,
    /// The id of the last request.
    request_id: i64,
    /// The diagnostics read from `messages`.
    diagnostics_received: u64,
}

impl Connection {
    /// Starts a server on the current runtime with short debounces and backoffs, connected to
    /// `database` or with the database connection disabled, and sets `overrides`. The client
    /// pauses its reading as `pauses` says.
    async fn start(
        database: Option<&TestDatabase>,
        overrides: &Overrides,
        pauses: Option<ReadPauses>,
        slots: usize,
    ) -> Self {
        let factory = ServerFactory::default()
            .with_workspace(std::sync::Arc::new(WorkspaceServer::with_backoff(BACKOFF)))
            .with_debounce(DebounceDurations {
                diagnostics_min: DEBOUNCE,
                diagnostics_max: DEBOUNCE,
                configuration_reload: DEBOUNCE,
            });
        let mut configuration = PartialConfiguration::init();
        configuration.merge_with(PartialConfiguration {
            db: Some(match database {
                Some(database) => database.configuration(),
                None => PartialDatabaseConfiguration {
                    disable_connection: Some(true),
                    ..Default::default()
                },
            }),
            ..Default::default()
        });
        let mut fs = MemoryFileSystem::default();
        fs.insert(
            Server::uri("postgres-language-server.jsonc")
                .to_file_path()
                .unwrap()
                .into_owned(),
            serde_json::to_string_pretty(&configuration).unwrap(),
        );
        let server = factory
            .create_with_fs(None, DynRef::Owned(Box::new(fs)))
            .with_messages_concurrent_max(slots);
        let activity = server.activity();
        let (writer, server_input) = tokio::io::duplex(CLIENT_PIPE_BYTES);
        let (server_output, reader) = tokio::io::duplex(SERVER_PIPE_BYTES);
        let server = tokio::spawn(server.accept(server_input, server_output));
        let writer = Arc::new(Mutex::new(writer));
        let (sender, messages) = mpsc::channel(MESSAGES_BUFFERED_MAX);
        let reader = tokio::spawn(Self::read(reader, Arc::clone(&writer), pauses, sender));
        let mut connection = Self {
            writer,
            burst: None,
            messages,
            received: VecDeque::new(),
            reader,
            server,
            activity,
            notifications_sent: 0,
            request_id: 0,
            diagnostics_received: 0,
        };
        connection
            .request(
                "initialize",
                json!({ "rootUri": Server::uri(""), "capabilities": {} }),
            )
            .await;
        connection.notify("initialized", json!({})).await;
        connection
            .notify(
                "workspace/didChangeConfiguration",
                json!({ "settings": null }),
            )
            .await;
        connection.set_overrides(overrides, database).await;
        connection
    }

    /// Reads the server's messages from `pipe`, answers the server's requests on `writer` as
    /// [`super::Client::run`] does, and sends the other messages to `messages`. Before every read,
    /// it pauses as `pauses` says.
    async fn read(
        mut pipe: DuplexStream,
        writer: Arc<Mutex<DuplexStream>>,
        mut pauses: Option<ReadPauses>,
        messages: mpsc::Sender<Value>,
    ) {
        let mut buffer = Vec::new();
        let mut chunk = vec![0; READ_BYTES];
        loop {
            while let Some(message) = Self::take_message(&mut buffer) {
                let method = message.get("method").and_then(Value::as_str);
                let Some(id) = message.get("id").filter(|_| method.is_some()) else {
                    if messages.send(message).await.is_err() {
                        return;
                    }
                    continue;
                };
                let response = if matches!(
                    method,
                    Some("workspace/inlayHint/refresh" | "workspace/semanticTokens/refresh")
                ) {
                    json!({ "jsonrpc": "2.0", "id": id, "result": null })
                } else {
                    json!({ "jsonrpc": "2.0", "id": id, "error": jsonrpc::Error::method_not_found() })
                };
                Self::write(&writer, &response).await;
            }
            if let Some(pauses) = &mut pauses {
                pauses.pause().await;
            }
            let read = pipe.read(&mut chunk).await.unwrap();
            if read == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Takes the first message off `buffer`, once all of it arrived.
    fn take_message(buffer: &mut Vec<u8>) -> Option<Value> {
        let header_end = buffer.windows(4).position(|window| window == b"\r\n\r\n")?;
        let length: usize = std::str::from_utf8(&buffer[..header_end])
            .unwrap()
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        let end = header_end + 4 + length;
        if buffer.len() < end {
            return None;
        }
        let message = serde_json::from_slice(&buffer[header_end + 4..end]).unwrap();
        buffer.drain(..end);
        Some(message)
    }

    /// Writes `message` to the server, framed as the transport reads it.
    async fn write(writer: &Mutex<DuplexStream>, message: &Value) {
        let frame = Self::frame(message);
        writer.lock().await.write_all(&frame).await.unwrap();
    }

    /// `message` as the transport reads it.
    fn frame(message: &Value) -> Vec<u8> {
        let body = message.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    /// Sends `message` of the client, or adds it to the burst.
    async fn send(&mut self, message: &Value) {
        match &mut self.burst {
            Some(burst) => burst.extend(Self::frame(message)),
            None => Self::write(&self.writer, message).await,
        }
    }

    /// Sends the messages since `burst` was set.
    async fn end_burst(&mut self) {
        if let Some(burst) = self.burst.take() {
            self.writer.lock().await.write_all(&burst).await.unwrap();
        }
    }

    /// Sends a notification, without waiting for its handler.
    async fn notify(&mut self, method: &str, params: impl Serialize) {
        // tower-lsp handles the protocol's `$/` notifications itself.
        if !method.starts_with("$/") {
            self.notifications_sent += 1;
        }
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.send(&message).await;
    }

    /// Sends a request, without waiting for its response, and returns its id.
    async fn send_request(&mut self, method: &str, params: impl Serialize) -> i64 {
        self.request_id += 1;
        let message =
            json!({ "jsonrpc": "2.0", "id": self.request_id, "method": method, "params": params });
        self.send(&message).await;
        self.request_id
    }

    /// Sends a request and returns its result. The messages that arrive before its response
    /// wait in `received`.
    async fn request(&mut self, method: &str, params: impl Serialize) -> Value {
        let id = self.send_request(method, params).await;
        loop {
            let message = self
                .receive(REQUEST_TIMEOUT)
                .await
                .unwrap_or_else(|| panic!("{method} didn't answer within {REQUEST_TIMEOUT:?}"));
            if message.get("id") == Some(&json!(id)) {
                let (_, result) = from_value::<Response>(message).unwrap().into_parts();
                return result.unwrap_or_else(|error| panic!("{method} failed: {error:?}"));
            }
            self.received.push_back(message);
        }
    }

    async fn set_overrides(&mut self, overrides: &Overrides, database: Option<&TestDatabase>) {
        self.request(
            "pgls/set_configuration_overrides",
            overrides.params(database),
        )
        .await;
    }

    /// The diagnostics that `message` publishes, if it is a `textDocument/publishDiagnostics`.
    fn diagnostics(message: &Value) -> Option<PublishDiagnosticsParams> {
        (message.get("method")?.as_str()? == "textDocument/publishDiagnostics")
            .then(|| from_value(message["params"].clone()).unwrap())
    }

    /// The next message of the server from `messages`, waiting at most `timeout`.
    async fn receive(&mut self, timeout: Duration) -> Option<Value> {
        let message = tokio::time::timeout(timeout, self.messages.recv())
            .await
            .ok()?
            .expect("the client reads until the server stops");
        if Self::diagnostics(&message).is_some() {
            self.diagnostics_received += 1;
        }
        Some(message)
    }

    /// The next message of the server, waiting at most `timeout`.
    async fn next(&mut self, timeout: Duration) -> Option<Value> {
        match self.received.pop_front() {
            Some(message) => Some(message),
            None => self.receive(timeout).await,
        }
    }

    /// The next message of the server that arrived.
    async fn try_next(&mut self) -> Option<Value> {
        self.next(Duration::ZERO).await
    }

    /// Waits until the server is idle, and returns the messages the client hasn't read yet,
    /// with every diagnostics the server published. The transport writes responses and
    /// notifications from two queues, so a response can overtake diagnostics: they are counted
    /// instead.
    async fn idle_messages(&mut self) -> Vec<Value> {
        let progress = self
            .activity
            .wait_until_idle(self.notifications_sent, IDLE_TIMEOUT)
            .await
            .unwrap();
        let mut messages: Vec<Value> = self.received.drain(..).collect();
        while self.diagnostics_received < progress.diagnostics_published {
            let message = self
                .receive(IDLE_TIMEOUT)
                .await
                .expect("the published diagnostics arrive");
            messages.push(message);
        }
        messages
    }

    /// Shuts the server down, and waits until the transport stopped.
    async fn stop(mut self) {
        self.request("shutdown", Value::Null).await;
        Self::write(&self.writer, &json!({ "jsonrpc": "2.0", "method": "exit" })).await;
        tokio::time::timeout(IDLE_TIMEOUT, self.server)
            .await
            .expect("the server stops after exit")
            .unwrap();
        self.reader.abort();
    }
}

/// A request that the client sent and whose response it hasn't read yet.
#[derive(Debug)]
struct PendingRequest {
    request: RequestKind,
    /// The document of the request, and its version and text when the client sent it.
    index: usize,
    version: i32,
    text: ClientText,
    position: Position,
    out_of_range: bool,
    cancel: bool,
}

/// A session: the server and the client's documents.
pub struct Simulation {
    connection: Connection,
    database: Option<TestDatabase>,
    uris: [Uri; DOCUMENTS],
    documents: [DocumentSlot; DOCUMENTS],
    overrides: Overrides,
    /// The requests in flight, by id.
    requests: HashMap<i64, PendingRequest>,
    /// The panics before the session started.
    panics: usize,
}

impl Simulation {
    /// Runs `cases` random sessions, or `PROPTEST_CASES`, with `database` if set, and panics with
    /// the shortest failing session that proptest finds, and the [`SESSION_VARIABLE`] that runs it
    /// again. proptest generates the bytes that [`Session::generate`] reads a session from.
    /// `SIMULATION_SECONDS` bounds the time for a long run: the sessions after it pass without
    /// running. With [`SESSION_VARIABLE`] set, runs only that session.
    pub fn run_random(database: Option<TestDatabase>, cases: u32) {
        if let Ok(hex) = std::env::var(SESSION_VARIABLE) {
            let bytes = Session::from_hex(&hex);
            let session = Session::generate(&mut Unstructured::new(&bytes), database.is_some())
                .unwrap_or_else(|error| panic!("{SESSION_VARIABLE} is no session: {error}"));
            Self::run(database, session);
            return;
        }
        let cases = std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|cases| cases.parse().ok())
            .unwrap_or(cases);
        let deadline = std::env::var("SIMULATION_SECONDS")
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .map(|seconds| Instant::now() + Duration::from_secs(seconds));
        // The failing sessions are saved next to this file, and run first the next time. A file
        // outside the test's crate root needs `WithSource`.
        let mut runner = TestRunner::new(Config {
            cases,
            source_file: Some(file!()),
            failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
                "proptest-regressions",
            ))),
            max_shrink_time: SHRINK_MILLIS,
            ..Config::default()
        });
        let result = runner.run(&Session::bytes(), |bytes| {
            if deadline.is_some_and(|deadline| Instant::now() > deadline) {
                return Ok(());
            }
            let session = Session::generate(&mut Unstructured::new(&bytes), database.is_some())
                .map_err(|error| TestCaseError::reject(error.to_string()))?;
            // The bytes don't tell what the session did, so the failure shows it.
            catch_unwind(AssertUnwindSafe(|| {
                Self::run(database.clone(), session.clone());
            }))
            .map_err(|panic| {
                QUIET.store(true, Ordering::SeqCst);
                let message = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("a panic without a message");
                TestCaseError::fail(format!("{message}\n{session:#?}"))
            })
        });
        QUIET.store(false, Ordering::SeqCst);
        match result {
            Ok(()) => {}
            Err(TestError::Fail(reason, bytes)) => panic!(
                "{reason}\nRun it again with {SESSION_VARIABLE}={}",
                Session::hex(&bytes)
            ),
            Err(error) => panic!("{error}"),
        }
    }

    /// Runs `session` on a runtime of its own, with `database` if set, and panics if a check
    /// fails.
    pub fn run(database: Option<TestDatabase>, session: Session) {
        Self::count_panics();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(pgls_workspace::WORKER_STACK_SIZE_BYTES)
            .build()
            .unwrap();
        runtime.block_on(async {
            let settings = Setting::initial(session.seed);
            let mut simulation =
                Self::start(database, session.pauses(), session.slots, settings).await;
            for action in session.actions {
                simulation.act(action).await;
                simulation.check_panics();
            }
            simulation.finish().await;
        });
    }

    /// Runs sessions that open a document and send one burst, with each number of slots of
    /// [`Session::SLOTS`] in turn. `BURST_SESSIONS` (`start..end`) picks others than the first
    /// `cases` seeds.
    pub fn run_bursts(cases: u64) {
        let seeds = std::env::var("BURST_SESSIONS")
            .ok()
            .and_then(|seeds| {
                let (start, end) = seeds.split_once("..")?;
                Some(start.parse().ok()?..end.parse().ok()?)
            })
            .unwrap_or(0..cases);
        for seed in seeds {
            let mut random = SplitMix64(seed);
            let session = Session {
                seed,
                delay_max: Duration::ZERO,
                slots: Session::SLOTS[(seed % Session::SLOTS.len() as u64) as usize],
                actions: vec![
                    Action::Open {
                        slot: 0,
                        text: "select 1;\n".to_string(),
                    },
                    Action::Burst {
                        document: 0,
                        seed: random.next(),
                        messages: random.pick(&[50, 150, Action::BURST_MESSAGES_MAX]),
                    },
                ],
            };
            let slots = session.slots;
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| Self::run(None, session))) {
                eprintln!(
                    "BURST_SESSIONS={seed}..{} fails, with {slots} slots",
                    seed + 1
                );
                std::panic::resume_unwind(panic);
            }
        }
    }

    /// Counts the panics of the test binary in [`PANICS`], including those the server catches,
    /// and prints them unless [`QUIET`].
    fn count_panics() {
        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            let default = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                PANICS.fetch_add(1, Ordering::SeqCst);
                if !QUIET.load(Ordering::SeqCst) {
                    default(info);
                }
            }));
        });
    }

    fn check_panics(&self) {
        assert_eq!(
            PANICS.load(Ordering::SeqCst),
            self.panics,
            "the server panicked, see the output"
        );
    }

    async fn start(
        database: Option<TestDatabase>,
        pauses: ReadPauses,
        slots: usize,
        settings: Vec<Setting>,
    ) -> Self {
        let mut overrides = Overrides::default();
        for setting in settings {
            overrides.set(setting);
        }
        let connection =
            Connection::start(database.as_ref(), &overrides, Some(pauses), slots).await;
        Self {
            connection,
            database,
            uris: std::array::from_fn(|index| Server::uri(&format!("simulation/{index}.sql"))),
            documents: Default::default(),
            overrides,
            requests: HashMap::new(),
            panics: PANICS.load(Ordering::SeqCst),
        }
    }

    /// The document that `document` picks among the open ones.
    fn pick(&self, document: usize) -> Option<usize> {
        DocumentSlot::pick(&self.documents, document)
    }

    fn text(&self, index: usize) -> ClientText {
        self.documents[index].open().unwrap().text().clone()
    }

    async fn change(&mut self, index: usize, version: i32, change: TextDocumentContentChangeEvent) {
        self.connection
            .notify(
                "textDocument/didChange",
                DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier {
                        uri: self.uris[index].clone(),
                        version,
                    },
                    content_changes: vec![change],
                },
            )
            .await;
    }

    /// Tells the server that the configuration file changed.
    async fn reload_configuration(&mut self) {
        self.connection
            .notify(
                "workspace/didChangeWatchedFiles",
                DidChangeWatchedFilesParams {
                    changes: vec![FileEvent {
                        uri: Server::uri("postgres-language-server.jsonc"),
                        typ: FileChangeType::CHANGED,
                    }],
                },
            )
            .await;
    }

    async fn act(&mut self, action: Action) {
        match action {
            Action::Open { slot, text } => {
                let index = slot % DOCUMENTS;
                if self.documents[index].is_open {
                    return;
                }
                let version = self.documents[index].next_version;
                self.connection
                    .notify(
                        "textDocument/didOpen",
                        DidOpenTextDocumentParams {
                            text_document: TextDocumentItem {
                                uri: self.uris[index].clone(),
                                language_id: "sql".to_string(),
                                version,
                                text: text.clone(),
                            },
                        },
                    )
                    .await;
                self.documents[index].opened(version, text);
            }
            Action::Edit {
                document,
                start,
                length,
                text,
            } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                let (range, edited) = self.text(index).edit(start, length, &text);
                let version = self.documents[index].open_mut().unwrap().push(Some(edited));
                let change = TextDocumentContentChangeEvent {
                    range: Some(range),
                    range_length: None,
                    text,
                };
                self.change(index, version, change).await;
            }
            Action::Replace { document, text } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                let version = self.documents[index]
                    .open_mut()
                    .unwrap()
                    .push(Some(ClientText(text.clone())));
                let change = TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text,
                };
                self.change(index, version, change).await;
            }
            Action::EditOutOfRange {
                document,
                line,
                character,
            } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                let text = self.text(index);
                let lines = u32::try_from(text.lines().len()).unwrap();
                let start = Position::new(lines + line, character);
                let out_of_range = TextDocumentContentChangeEvent {
                    range: Some(Range::new(
                        start,
                        Position::new(start.line, start.character + 1),
                    )),
                    range_length: None,
                    text: "x".to_string(),
                };
                let version = self.documents[index].open_mut().unwrap().push(None);
                self.change(index, version, out_of_range).await;
                let version = self.documents[index]
                    .open_mut()
                    .unwrap()
                    .push(Some(text.clone()));
                let resync = TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: text.0,
                };
                self.change(index, version, resync).await;
            }
            Action::Save { document } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                self.connection
                    .notify(
                        "textDocument/didSave",
                        DidSaveTextDocumentParams {
                            text_document: TextDocumentIdentifier {
                                uri: self.uris[index].clone(),
                            },
                            text: None,
                        },
                    )
                    .await;
            }
            Action::Close { document } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                self.connection
                    .notify(
                        "textDocument/didClose",
                        DidCloseTextDocumentParams {
                            text_document: TextDocumentIdentifier {
                                uri: self.uris[index].clone(),
                            },
                        },
                    )
                    .await;
                self.documents[index].closed();
            }
            Action::Request {
                document,
                request,
                at,
                out_of_range,
                cancel,
                wait,
            } => {
                let Some(index) = self.pick(document) else {
                    return;
                };
                let uri = self.uris[index].clone();
                let text = self.text(index);
                let end = text.position(text.0.len());
                let position = if out_of_range {
                    Position::new(end.line + 2, 3)
                } else {
                    text.position(text.byte_offset(at % (text.char_count() + 1)))
                };
                let id = self
                    .connection
                    .send_request(request.method(), request.params(uri, position, end))
                    .await;
                if cancel {
                    self.connection
                        .notify("$/cancelRequest", json!({ "id": id }))
                        .await;
                }
                let version = self.documents[index].open().unwrap().version();
                let pending = PendingRequest {
                    request,
                    index,
                    version,
                    text,
                    position,
                    out_of_range,
                    cancel,
                };
                self.requests.insert(id, pending);
                if wait {
                    self.receive_until(|requests| !requests.contains_key(&id))
                        .await;
                }
            }
            Action::Burst {
                document,
                seed,
                messages,
            } => {
                if self.pick(document).is_none() {
                    return;
                }
                let mut random = SplitMix64(seed);
                let request = |random: &mut SplitMix64| Action::Request {
                    document,
                    request: random.pick(&RequestKind::ALL),
                    at: random.next() as usize,
                    out_of_range: false,
                    cancel: false,
                    wait: false,
                };
                // The more requests, the sooner the transport's task has to yield.
                let edits_per_request = random.pick(&[1, 2, 7]);
                self.connection.burst = Some(Vec::new());
                for _ in 0..messages {
                    let edit = Action::Edit {
                        document,
                        start: random.next() as usize,
                        length: 0,
                        text: random.pick(&["a", " ", "1", "\n", "b,"]).to_string(),
                    };
                    Box::pin(self.act(edit)).await;
                    if random.next().is_multiple_of(edits_per_request) {
                        Box::pin(self.act(request(&mut random))).await;
                    }
                }
                Box::pin(self.act(request(&mut random))).await;
                self.connection.end_burst().await;
            }
            Action::Wait { millis } => {
                tokio::time::sleep(Duration::from_millis(millis)).await;
            }
            Action::Configure(setting) => {
                self.overrides.set(setting);
                self.connection
                    .set_overrides(&self.overrides, self.database.as_ref())
                    .await;
            }
            Action::ReloadConfiguration => self.reload_configuration().await,
            Action::SetDatabase(fault) => {
                self.overrides.database = fault;
                self.connection
                    .set_overrides(&self.overrides, self.database.as_ref())
                    .await;
            }
            Action::TerminateBackends => {
                if let Some(database) = &self.database {
                    database.terminate_backends().await;
                }
            }
            Action::Settle => self.settle().await,
        }
        while let Some(message) = self.connection.try_next().await {
            self.receive(message);
        }
    }

    /// Checks a message of the server: diagnostics or a response.
    fn receive(&mut self, message: Value) {
        if let Some(params) = Connection::diagnostics(&message) {
            self.check_published(params);
        } else if message.get("method").is_none() {
            self.check_response(from_value(message).unwrap());
        }
    }

    /// Reads the server's messages until `done`, at most [`REQUEST_TIMEOUT`] for each.
    async fn receive_until(&mut self, done: impl Fn(&HashMap<i64, PendingRequest>) -> bool) {
        while !done(&self.requests) {
            let Some(message) = self.connection.next(REQUEST_TIMEOUT).await else {
                panic!(
                    "requests didn't answer within {REQUEST_TIMEOUT:?}: {:#?}",
                    self.requests
                );
            };
            self.receive(message);
        }
    }

    /// Checks the response to a request. Its result is for the text the client had when it sent
    /// the request. If the client changed or closed the document since, the server may answer
    /// `ContentModified` instead.
    fn check_response(&mut self, response: Response) {
        let (id, result) = response.into_parts();
        let pending = match &id {
            Id::Number(id) => self.requests.remove(id),
            _ => None,
        };
        let Some(pending) = pending else {
            panic!("a response to no request in flight: {id:?}");
        };
        let method = pending.request.method();
        match result {
            Ok(result) => pending
                .request
                .check(result, &pending.text, &self.uris[pending.index]),
            Err(error) => {
                let changed = self.documents[pending.index]
                    .open()
                    .is_none_or(|document| document.version() != pending.version);
                assert!(
                    pending.out_of_range
                        || (pending.cancel && error.code == ErrorCode::RequestCancelled)
                        || (changed && error.code == ErrorCode::ContentModified),
                    "{method} at {:?} of version {} of document {} failed: {error:?}",
                    pending.position,
                    pending.version,
                    pending.index
                );
            }
        }
    }

    fn check_published(&mut self, params: PublishDiagnosticsParams) {
        let index = self
            .uris
            .iter()
            .position(|uri| *uri == params.uri)
            .unwrap_or_else(|| panic!("diagnostics of an unknown document: {:?}", params.uri));
        self.documents[index].check_published(index, None, params);
    }

    /// Settles the server and stops it, see [`Simulation::settle`].
    async fn finish(mut self) {
        self.settle().await;
        self.connection.stop().await;
    }

    /// Reads the responses to every request in flight, and the messages of the server until it is
    /// idle.
    async fn receive_until_idle(&mut self) {
        self.receive_until(HashMap::is_empty).await;
        for message in self.connection.idle_messages().await {
            self.receive(message);
        }
    }

    /// Repairs the database, reads the responses to every request in flight, waits until the
    /// server is idle, and checks that the last diagnostics of every closed document cleared
    /// them, and that the last diagnostics of every open document are for its current version
    /// and equal those of a fresh server that opens the current texts. A session settles at its
    /// end, and also in between, so that a wrong result is caught before a later action replaces
    /// it.
    async fn settle(&mut self) {
        if self.database.is_some() {
            self.overrides.database = DatabaseFault::None;
            self.connection
                .set_overrides(&self.overrides, self.database.as_ref())
                .await;
            // A fault can fail a catalog load that is still in flight, e.g. `TerminateBackends`
            // kills its connections, and its backoff starts only when it returns. Once the server
            // is idle, every failure so far has returned. Then their backoffs expire, and the
            // reload checks every document against the database again.
            self.receive_until_idle().await;
            tokio::time::sleep(BACKOFF.max * 2).await;
            self.reload_configuration().await;
        }
        self.receive_until_idle().await;

        // The fresh server is the reference, without delays.
        let mut fresh = Connection::start(
            self.database.as_ref(),
            &self.overrides,
            None,
            MESSAGES_CONCURRENT_MAX,
        )
        .await;
        for (index, slot) in self.documents.iter().enumerate() {
            if let Some(document) = slot.open() {
                fresh
                    .notify(
                        "textDocument/didOpen",
                        DidOpenTextDocumentParams {
                            text_document: TextDocumentItem {
                                uri: self.uris[index].clone(),
                                language_id: "sql".to_string(),
                                version: document.version(),
                                text: document.text().0.clone(),
                            },
                        },
                    )
                    .await;
            }
        }
        let mut expected: [Option<Vec<Diagnostic>>; DOCUMENTS] = Default::default();
        for message in fresh.idle_messages().await {
            let Some(params) = Connection::diagnostics(&message) else {
                continue;
            };
            if let Some(index) = self.uris.iter().position(|uri| *uri == params.uri) {
                expected[index] = Some(params.diagnostics);
            }
        }
        fresh.stop().await;

        for (index, slot) in self.documents.iter().enumerate() {
            slot.check_settled(
                index,
                expected[index].as_deref().map(ClientDocument::sorted),
            );
        }
        self.check_panics();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sessions of [`a_settle_waits_for_the_loads_that_the_faults_broke`]. Without the wait,
    /// about a quarter of them fail: those whose broken load returns after the backoffs.
    const BROKEN_LOAD_SESSIONS: usize = 8;

    /// A catalog load whose connections `TerminateBackends` killed fails only when it returns,
    /// which can be after the settle at the end repaired the database and waited for the
    /// backoffs. Its backoff starts then, so the run of the reload found no
    /// catalog, and nothing checked the document again. A request doesn't hold the settings
    /// while it loads the catalog, so the settle's change of the settings doesn't wait for it.
    #[pgls_test_utils::db_test]
    async fn a_settle_waits_for_the_loads_that_the_faults_broke(test_db: PgPool) {
        let database = TestDatabase::new(&test_db, &pgls_test_utils::db::database_url().unwrap());
        let session = Session {
            seed: 0,
            delay_max: Duration::ZERO,
            slots: MESSAGES_CONCURRENT_MAX,
            actions: vec![
                Action::Open {
                    slot: 0,
                    text: "select * from t;\n".to_string(),
                },
                // The debounced run starts loading the catalog.
                Action::Wait { millis: 20 },
                Action::TerminateBackends,
            ],
        };
        tokio::task::spawn_blocking(move || {
            for _ in 0..BROKEN_LOAD_SESSIONS {
                Simulation::run(Some(database.clone()), session.clone());
            }
        })
        .await
        .unwrap();
    }
}
