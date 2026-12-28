//! Drives the real [`SessionState`] through the orders in which a session's events can reach it:
//! the client's messages, in the order it sent them, and the completions of the effects that the
//! session's task starts (runs, publishes, and the queries of requests), and the session's timer,
//! on a simulated clock. Only *when* an effect completes or the timer fires is chosen here. What a
//! run finds comes from a real workspace through [`Analyse::execute`], and the workspace's
//! documents change by the [`Write`]s of the steps, which number each text.
//!
//! [`World::explore`] tries every order of a small session on one document, with the bounds of
//! the TLA+ model that it replaced; [`World::run_random`] follows one seeded order of a session
//! that [`Session::generate`] makes, on three documents. Checked:
//! - after every step, that the workspace has a document's text exactly while it is open, with the
//!   generation that the session's state of the document has;
//! - for every publish the client receives: within one open, the version never goes back (I1);
//!   nothing of an open comes after its clear, and a clear comes once and only after the
//!   publishes of earlier opens (I2); diagnostics are those of their version's text;
//! - a request reads the workspace with its snapshot's generation and, if the workspace still has
//!   it, reads the text the client had when it sent the request (I9) and converts what it read
//!   with the line index of that text (I10);
//! - whenever the server has nothing left to do, the client shows what a fresh session and
//!   workspace publish for its texts (I5);
//! - #1371: whenever the server has nothing left to do and the database is up, no open document shows
//!   a run or a request without it.
//! - #1692: a new version of the schema checks each document at most once again, and only one that
//!   ran with another version. So a database that stays down checks nothing again endlessly.
//!
//! The database is not real: whether a run or request finds it is the choice of when it goes down
//! or comes back. The world does what the workspace does for its clients: a schema that a run or
//! request missed is loaded by a retry, or by the next run or request that finds the database, and
//! has a new version then.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test should fail loudly on what it didn't expect"
)]
#![cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "the exhaustive explorations run in the tests; the `lsp_steps` fuzz target only walks"
    )
)]

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arbitrary::Unstructured;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::{PartialConfiguration, PartialLinterConfiguration};
use pgls_fs::PgLSPath;
use pgls_line_index::{LineIndex, PositionEncoding, WideEncoding};
use pgls_workspace::Workspace;
use pgls_workspace::workspace::maintenance::{DatabaseId, SchemaState, SchemaVersion};
use pgls_workspace::workspace::server::WorkspaceServer;
use pgls_workspace::workspace::{
    CloseFileParams, FindProjectParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
    UpdateSettingsParams,
};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use tower_lsp_server::ls_types::{self as lsp, PublishDiagnosticsParams, Uri};

pub(super) mod faults;

use super::Server;
use super::simulation::{
    Action, ClientDocument, ClientText, DOCUMENTS, DatabaseFault, DocumentSlot, Session, Setting,
    SplitMix64,
};
use crate::documents::Document;
use crate::session::{DebounceDurations, document_path};
use crate::session_state::{Analyse, Effect, Event, SessionState, Write};

/// The version of every open, so that a reopen repeats a version (#1008).
const OPEN_VERSION: i32 = 1;

/// The texts of the exhaustive exploration, see [`World::text`]: a lint that the linter setting
/// turns off, and a syntax error, on lines that differ, so that a diagnostic converted with the
/// line index of another text has another range.
const TEXTS: [&str; 4] = [
    "select 1;\n",
    "drop table t;\nselect 1;\n",
    "select 1;\n\nselect from;\ndrop table t;\n",
    "\ndrop table t;\n",
];

/// The most states the exhaustive exploration visits; the bounds of the tests stay below.
const STATES_MAX: usize = 16_000_000;

/// The most choices of a random session, beyond its actions.
const RANDOM_STEPS_MAX: usize = 10_000;

/// What the client of the exhaustive exploration does at most: open the document `opens` times,
/// change it up to `version`, change the configuration once, and send one request. With
/// `database`, the database is down at first and comes back once.
#[derive(Clone, Copy, Debug)]
struct Bounds {
    opens: u32,
    version: i32,
    configure: bool,
    request: bool,
    database: bool,
}

/// What the client sent that the session's task hasn't handled yet.
#[derive(Clone, Hash, Debug)]
enum Message {
    Open {
        doc: usize,
        text: Arc<str>,
    },
    Change {
        doc: usize,
        version: i32,
        text: Arc<str>,
    },
    Save {
        doc: usize,
    },
    Close {
        doc: usize,
    },
    Refresh,
    /// The snapshot query of a request.
    Snapshot {
        request: usize,
    },
}

/// One thing that can happen next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Open,
    Change,
    Close,
    Config,
    Request,
    /// The task handles the oldest message.
    Deliver,
    /// A run reads the workspace.
    Execute(usize),
    /// A run reports back.
    Complete(usize),
    /// A publish in flight reaches the client.
    Publish(usize),
    /// The clock advances to the core's next deadline, and the timer fires.
    AdvanceTo,
    /// The database comes back.
    DatabaseUp,
    /// The session asks for the state of the databases, after a change or at its time.
    Poll,
    /// A retry of the workspace returns.
    Retry(usize),
    /// A request reads the workspace with its snapshot's generation, and converts what it read.
    Read(usize),
    /// The client, the configuration, the database or the clock of [`faults`] do something.
    Act(faults::Act),
}

/// A publish on its way to the client, with the time the document was open that it belongs to.
#[derive(Clone, Debug)]
struct Publish {
    doc: usize,
    open: u32,
    version: Option<i32>,
    diagnostics: Vec<lsp::Diagnostic>,
}

/// A request of the client: the text it had, and its snapshot.
#[derive(Clone, Debug)]
struct Request {
    doc: usize,
    text: Arc<str>,
    snapshot: Option<Document>,
    /// The value of [`World::refreshes`] when it was sent.
    refreshes: u64,
}

impl Request {
    /// Reads `file`, the generation and text that the workspace has, as the workspace does for a
    /// read that names the snapshot's generation, and converts what it read with the line index
    /// of the snapshot as `LSPServer::run_document_request` does. `None` if the workspace refused
    /// the read, and the request answered `ContentModified`.
    fn read(&self, file: Option<&(u64, Arc<str>)>) -> Option<()> {
        let snapshot = self.snapshot.as_ref()?;
        let (_, read) = file.filter(|(generation, _)| Some(*generation) == snapshot.generation)?;
        assert!(
            *snapshot.line_index == LineIndex::new(read),
            "I10: a request converted what it read of {read:?} with the line index of another text"
        );
        assert_eq!(
            *read, self.text,
            "I9: a request read another text than the client had"
        );
        Some(())
    }
}

/// The workspaces that runs read: a live one that the steps change (random mode), and a scratch
/// one that a fresh analysis of a text opens, and that the exhaustive mode sets to what the
/// workspace holds when a run reads it.
struct Workspaces {
    uris: Vec<Uri>,
    live: Option<(Arc<WorkspaceServer>, ProjectKey)>,
    scratch: (Arc<WorkspaceServer>, ProjectKey),
    /// The simulated databases, the clock and the projects of [`faults`], whose scratch workspace
    /// has the settings of the live one.
    faults: Option<faults::Faults>,
    /// The diagnostics of a fresh analysis, see [`ClientDocument::sorted`], by linter setting and
    /// text.
    fresh: [FxHashMap<String, Vec<String>>; 2],
    /// What the runs found, which a run refers to by its index.
    results: Vec<RunResult>,
    /// The index of the result of a run of the exhaustive exploration, by what it depends on.
    analyses: FxHashMap<AnalysisKey, usize>,
}

/// What a run found, the version of the schema when it began, whether its diagnostics
/// are only those that need none, and whether it missed the schema, which only the world without
/// [`faults`] knows.
type RunResult = (
    Option<Vec<pgls_diagnostics::serde::Diagnostic>>,
    Option<SchemaVersion>,
    bool,
    bool,
);

/// What the result of a run of the exhaustive exploration depends on, see
/// [`Workspaces::analyses`].
#[derive(PartialEq, Eq, Hash)]
struct AnalysisKey {
    /// The text that the workspace holds, if it has the document.
    file: Option<Arc<str>>,
    linter: bool,
    /// The version of the schema.
    version: u64,
    /// Whether the run didn't find the database.
    without_database: bool,
}

impl Workspaces {
    const ENCODING: PositionEncoding = PositionEncoding::Wide(WideEncoding::Utf16);

    /// The settings of a workspace without a database, with or without the linter.
    fn set_linter(workspace: &WorkspaceServer, project_key: ProjectKey, linter: bool) {
        let mut configuration = PartialConfiguration::init();
        configuration.db = Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        });
        configuration.linter = Some(PartialLinterConfiguration {
            enabled: Some(linter),
            ..Default::default()
        });
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration,
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            })
            .unwrap();
    }

    fn new(documents: usize, live: bool) -> Self {
        let workspace = || {
            let workspace = Arc::new(WorkspaceServer::new());
            let key = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .unwrap();
            Self::set_linter(&workspace, key, true);
            (workspace, key)
        };
        Self {
            uris: (0..documents)
                .map(|doc| Server::uri(&format!("doc{doc}.sql")))
                .collect(),
            live: live.then(workspace),
            scratch: workspace(),
            faults: None,
            fresh: Default::default(),
            results: Vec::new(),
            analyses: FxHashMap::default(),
        }
    }

    fn doc(&self, uri: &Uri) -> usize {
        self.uris.iter().position(|u| u == uri).unwrap()
    }

    /// The project of `uri` in `workspace`, found as the session finds it: the project whose
    /// folder contains it, else `fallback`, the project without a folder.
    fn project_key(workspace: &WorkspaceServer, fallback: ProjectKey, uri: &Uri) -> ProjectKey {
        let path = PgLSPath::new(document_path(uri));
        workspace
            .find_project(FindProjectParams { path })
            .ok()
            .flatten()
            .unwrap_or(fallback)
    }

    /// Writes `write` to `workspace` as the session does: a write that fails closes the file.
    fn write(workspace: &WorkspaceServer, fallback: ProjectKey, write: Write) -> Option<u64> {
        let uri = write.uri().clone();
        let project_key = Self::project_key(workspace, fallback, &uri);
        write.apply(workspace, project_key).unwrap_or_else(|_| {
            let path = PgLSPath::new(document_path(&uri));
            let _ = workspace.close_file(CloseFileParams { project_key, path });
            None
        })
    }

    /// Runs `analyse` on the scratch workspace with `text`, or closed.
    fn scratch_run(
        &self,
        analyse: &Analyse,
        file: Option<&str>,
        linter: bool,
    ) -> Option<Vec<pgls_diagnostics::serde::Diagnostic>> {
        let (workspace, key) = &self.scratch;
        let path = PgLSPath::new(document_path(&analyse.uri));
        Self::set_linter(workspace, *key, linter);
        match file {
            Some(text) => {
                workspace
                    .open_file(OpenFileParams {
                        project_key: *key,
                        path,
                        version: OPEN_VERSION,
                        content: text.to_string(),
                    })
                    .unwrap();
            }
            None => {
                let _ = workspace.close_file(CloseFileParams {
                    project_key: *key,
                    path,
                });
            }
        }
        analyse.execute(&**workspace, *key).0
    }

    /// The diagnostics that a fresh session and workspace publish for `text`.
    fn fresh(&mut self, doc: usize, text: &str, linter: bool) -> Vec<String> {
        // With faults, the scratch workspace has the live one's settings and schemas, and the
        // cache is cleared when they change.
        let (linter, cached) = match &mut self.faults {
            Some(faults) => (true, faults.fresh_key(&self.scratch.0, doc, text)),
            None => (linter, text.to_string()),
        };
        if let Some(diagnostics) = self.fresh[usize::from(linter)].get(&cached) {
            return diagnostics.clone();
        }
        let (workspace, project_key) = &self.scratch;
        if self.faults.is_none() {
            Self::set_linter(workspace, *project_key, linter);
        }
        let mut core = SessionState::new(DebounceDurations::default(), Self::ENCODING);
        let mut effects = VecDeque::new();
        let mut published = None;
        let mut next = Vec::new();
        let write = |write: Write| Self::write(workspace, *project_key, write);
        core.step(
            Duration::ZERO,
            Event::DidOpen {
                uri: self.uris[doc].clone(),
                version: 0,
                text: text.to_string(),
            },
            write,
            &mut next,
        );
        effects.extend(next.drain(..));
        while let Some(effect) = effects.pop_front() {
            match effect {
                Effect::Analyse(analyse) => {
                    // This loop doesn't run what brings the schema.
                    let analyse = Analyse {
                        early: false,
                        ..analyse
                    };
                    let key = Self::project_key(workspace, *project_key, &analyse.uri);
                    let (diagnostics, schema, early) = analyse.execute(&**workspace, key);
                    let analysed = Event::Analysed {
                        slot: analyse.slot,
                        run: analyse.run,
                        diagnostics,
                        schema,
                        early,
                    };
                    core.step(Duration::ZERO, analysed, write, &mut next);
                    effects.extend(next.drain(..));
                }
                Effect::Send { diagnostics, .. } => {
                    published = Some(ClientDocument::sorted(&diagnostics));
                }
                Effect::Recheck(_) | Effect::RefreshEditorFeatures => {}
            }
        }
        let diagnostics = published.expect("a fresh session publishes");
        self.fresh[usize::from(linter)].insert(cached, diagnostics.clone());
        diagnostics
    }
}

/// The state of a session: the core, what is in flight, the workspace and the client.
#[derive(Clone)]
struct World {
    core: SessionState,
    messages: VecDeque<Message>,
    /// The runs started, and the index of what they found once they read the workspace.
    runs: Vec<(Analyse, Option<usize>)>,
    in_flight: Vec<Publish>,
    /// The generation and text the workspace holds of each document.
    workspace: Vec<Option<(u64, Arc<str>)>>,
    /// The number of texts written to the simulated workspace, the generation of the next one
    /// without a live workspace.
    written: u64,
    linter: bool,
    configured: bool,
    client: Vec<DocumentSlot>,
    /// How many didOpens of each document the task handled: the time open a publish belongs to.
    handled_opens: Vec<u32>,
    /// The simulated time since the session started.
    now: Duration,
    /// Whether the database is reachable.
    database: bool,
    /// Whether a run or request missed the schema since its version changed.
    missed: bool,
    /// The version of the schema.
    version: u64,
    /// Whether the state of the database may have changed since the last poll.
    changed: bool,
    /// Like `changed`, set by the live workspace of [`faults`].
    woken: Arc<AtomicBool>,
    /// Whether a poll follows a change at once: when the database can't go down, the order of the
    /// polls only multiplies the states.
    polls_at_once: bool,
    /// The databases of the open documents, as the workspace knows them.
    interest: Vec<DatabaseId>,
    /// When the session polls again, also if nothing changes.
    poll_at: Option<Duration>,
    /// The retries in flight of the live workspace of [`faults`].
    retries: usize,
    /// Whether the newest run of each document whose diagnostics the session published didn't
    /// find the database.
    ran_without: Vec<bool>,
    /// The runs in flight whose diagnostics the session drops: a newer run of their document
    /// started, or it changed or closed since.
    superseded: Vec<u64>,
    /// Whether a request of each open document answered without the database since the client
    /// last requested inlay hints and semantic tokens again.
    answered_without: Vec<bool>,
    /// How often the client was asked to request them again. It then ignores the answers to the
    /// requests before.
    refreshes: u64,
    /// The runs of each document that reported back.
    completed: Vec<usize>,
    /// The requests sent, `None` once answered.
    requests: Vec<Option<Request>>,
    /// The choices so far, for the report of a failure.
    trace: Vec<Choice>,
    /// The last steps of the core, for the report of a failure of [`faults`], at most
    /// [`World::LOG_MAX`].
    log: VecDeque<String>,
}

impl World {
    fn new(documents: usize) -> Self {
        Self {
            core: SessionState::new(DebounceDurations::default(), Workspaces::ENCODING),
            messages: VecDeque::new(),
            runs: Vec::new(),
            in_flight: Vec::new(),
            workspace: vec![None; documents],
            written: 0,
            linter: true,
            configured: false,
            client: vec![DocumentSlot::default(); documents],
            handled_opens: vec![0; documents],
            now: Duration::ZERO,
            database: true,
            missed: false,
            version: 0,
            changed: false,
            woken: Arc::default(),
            polls_at_once: false,
            interest: Vec::new(),
            poll_at: None,
            retries: 0,
            ran_without: vec![false; documents],
            superseded: Vec::new(),
            answered_without: vec![false; documents],
            refreshes: 0,
            completed: vec![0; documents],
            requests: Vec::new(),
            trace: Vec::new(),
            log: VecDeque::new(),
        }
    }

    /// The text of version `version` of the `open`th open: another one for each, so that a
    /// reopen repeats a version, but not its text (#1008).
    fn text(open: u32, version: i32) -> Arc<str> {
        let index = 2 * (open as usize - 1) + version as usize - 1;
        TEXTS[index % TEXTS.len()].into()
    }

    fn fingerprint(&self) -> u64 {
        let (mut runs, mut generations) = (Vec::new(), Vec::new());
        self.core.ids(&mut runs, &mut generations);
        runs.extend(self.runs.iter().map(|(analyse, _)| analyse.run));
        generations.extend(
            self.requests
                .iter()
                .flatten()
                .filter_map(|r| r.snapshot.as_ref().and_then(|doc| doc.generation)),
        );
        generations.extend(
            self.workspace
                .iter()
                .flatten()
                .map(|(generation, _)| *generation),
        );
        for ids in [&mut runs, &mut generations] {
            ids.sort_unstable();
            ids.dedup();
        }
        let rank = |ids: &[u64], id: u64| ids.binary_search(&id).ok();
        let mut state = FxHasher::default();
        self.core
            .fingerprint(&mut state, self.now, &runs, &generations);
        self.messages.hash(&mut state);
        for (analyse, result) in &self.runs {
            (analyse.slot, rank(&runs, analyse.run), result).hash(&mut state);
        }
        for request in &self.requests {
            request
                .as_ref()
                .map(|r| {
                    let generation = r
                        .snapshot
                        .as_ref()
                        .map(|d| d.generation.map(|g| rank(&generations, g)));
                    (r.doc, &r.text, generation, r.refreshes == self.refreshes)
                })
                .hash(&mut state);
        }
        for publish in &self.in_flight {
            (publish.doc, publish.open, publish.version).hash(&mut state);
            for diagnostic in &publish.diagnostics {
                (diagnostic.range, &diagnostic.message).hash(&mut state);
            }
        }
        for file in &self.workspace {
            file.as_ref()
                .map(|(generation, text)| (rank(&generations, *generation), text))
                .hash(&mut state);
        }
        (self.linter, self.configured).hash(&mut state);
        (self.database, self.missed, self.version, self.changed).hash(&mut state);
        self.interest.hash(&mut state);
        (&self.ran_without, &self.answered_without).hash(&mut state);
        let mut superseded: Vec<_> = self
            .superseded
            .iter()
            .map(|&run| rank(&runs, run))
            .collect();
        superseded.sort_unstable();
        superseded.hash(&mut state);
        (&self.client, &self.handled_opens).hash(&mut state);
        state.finish()
    }

    /// The steps that [`World::log`] keeps.
    const LOG_MAX: usize = 400;

    /// `event` in a line of [`World::log`].
    fn describe(event: &Event, workspaces: &Workspaces) -> String {
        let doc = |uri: &Uri| workspaces.doc(uri);
        match event {
            Event::DidOpen { uri, version, .. } => format!("open {} at {version}", doc(uri)),
            Event::DidChange { uri, version, .. } => format!("change {} to {version}", doc(uri)),
            Event::DidSave { uri } => format!("save {}", doc(uri)),
            Event::DidClose { uri } => format!("close {}", doc(uri)),
            Event::Timer => "timer".to_string(),
            Event::Refresh => "refresh".to_string(),
            Event::Analysed {
                slot,
                run,
                diagnostics,
                schema,
                early,
            } => format!(
                "run {run} in slot {slot} found {:?} with {schema:?}, early {early}",
                diagnostics.as_ref().map(Vec::len)
            ),
            Event::Sent => "sent".to_string(),
            Event::Schemas(schemas) => format!("schemas {schemas:?}"),
        }
    }

    /// The choices of the server, in a fixed order.
    fn server_choices(&self) -> Vec<Choice> {
        let mut choices = Vec::new();
        if !self.messages.is_empty() {
            choices.push(Choice::Deliver);
        }
        for (index, (_, result)) in self.runs.iter().enumerate() {
            choices.push(match result {
                None => Choice::Execute(index),
                Some(_) => Choice::Complete(index),
            });
        }
        choices.extend((0..self.in_flight.len()).map(Choice::Publish));
        if self.next_deadline().is_some() {
            choices.push(Choice::AdvanceTo);
        }
        if self.is_changed() {
            choices.push(Choice::Poll);
        }
        choices.extend((0..self.retries_in_flight()).map(Choice::Retry));
        for (index, request) in self.requests.iter().enumerate() {
            let Some(request) = request else {
                continue;
            };
            if request.snapshot.is_some() {
                choices.push(Choice::Read(index));
            }
        }
        choices
    }

    /// The choices of the client of the exhaustive exploration, on document 0.
    fn client_choices(&self, bounds: Bounds) -> Vec<Choice> {
        let client = &self.client[0];
        let mut choices = Vec::new();
        if !client.is_open && client.opens < bounds.opens {
            choices.push(Choice::Open);
        }
        if client
            .open()
            .is_some_and(|doc| doc.version() < bounds.version)
        {
            choices.push(Choice::Change);
        }
        if client.is_open {
            choices.push(Choice::Close);
            if bounds.request && self.requests.is_empty() {
                choices.push(Choice::Request);
            }
        }
        if bounds.configure && !self.configured {
            choices.push(Choice::Config);
        }
        if !self.database {
            choices.push(Choice::DatabaseUp);
        }
        choices
    }

    fn send(&mut self, message: Message) {
        self.messages.push_back(message);
    }

    /// The client opens `doc` with `text`.
    fn open(&mut self, doc: usize, text: Arc<str>) {
        self.client[doc].opened(OPEN_VERSION, text.to_string());
        self.send(Message::Open { doc, text });
    }

    /// The client changes `doc` to `text`.
    fn change(&mut self, doc: usize, text: Arc<str>) {
        let version = self.client[doc]
            .open_mut()
            .unwrap()
            .push(Some(ClientText(text.to_string())));
        self.send(Message::Change { doc, version, text });
    }

    fn close(&mut self, doc: usize) {
        self.client[doc].closed();
        self.send(Message::Close { doc });
    }

    /// The client changes the linter setting, which the server loads at once and then refreshes.
    fn configure(&mut self, linter: bool, workspaces: &Workspaces) {
        self.linter = linter;
        self.configured = true;
        if let Some((live, key)) = &workspaces.live {
            Workspaces::set_linter(live, *key, linter);
        }
        self.send(Message::Refresh);
    }

    fn request(&mut self, doc: usize) {
        self.requests.push(Some(Request {
            doc,
            text: self.client[doc].open().unwrap().text().0.as_str().into(),
            snapshot: None,
            refreshes: self.refreshes,
        }));
        self.send(Message::Snapshot {
            request: self.requests.len() - 1,
        });
    }

    /// Runs `check` on the world, and reports the choices that led to it if it fails.
    fn checked(&mut self, check: impl FnOnce(&mut Self)) {
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| check(self))) {
            eprintln!("after {} choices: {:?}", self.trace.len(), self.trace);
            resume_unwind(panic);
        }
    }

    fn apply(&mut self, choice: Choice, workspaces: &mut Workspaces) {
        self.trace.push(choice);
        self.checked(|world| world.choose(choice, workspaces));
    }

    fn choose(&mut self, choice: Choice, workspaces: &mut Workspaces) {
        match choice {
            Choice::Open => self.open(0, Self::text(self.client[0].opens + 1, OPEN_VERSION)),
            Choice::Change => {
                let version = self.client[0].open().unwrap().version() + 1;
                self.change(0, Self::text(self.client[0].opens, version));
            }
            Choice::Close => self.close(0),
            Choice::Config => self.configure(!self.linter, workspaces),
            Choice::Request => self.request(0),
            Choice::Deliver => {
                let message = self.messages.pop_front().unwrap();
                self.deliver(message, workspaces);
            }
            Choice::Execute(index) => {
                // What the database adds to the diagnostics isn't simulated, only the version of
                // its schema when the run began.
                let schema = Some(self.schema());
                let without_database = !self.uses_database();
                let analyse = &self.runs[index].0;
                let doc = workspaces.doc(&analyse.uri);
                let result = match &workspaces.live {
                    Some((live, key)) => {
                        let key = Workspaces::project_key(live, *key, &analyse.uri);
                        let (found, live_schema, early) = analyse.execute(&**live, key);
                        let result = match &workspaces.faults {
                            Some(_) => (found, live_schema, early, false),
                            None => (found, schema, false, without_database),
                        };
                        workspaces.results.push(result);
                        workspaces.results.len() - 1
                    }
                    None => {
                        let file = self.workspace[doc].as_ref().map(|(_, text)| text.clone());
                        let key = AnalysisKey {
                            file,
                            linter: self.linter,
                            version: schema.map_or(0, |schema| schema.version),
                            without_database,
                        };
                        match workspaces.analyses.get(&key) {
                            Some(&result) => result,
                            None => {
                                let file = key.file.as_deref();
                                let found = workspaces.scratch_run(analyse, file, self.linter);
                                workspaces
                                    .results
                                    .push((found, schema, false, without_database));
                                let index = workspaces.results.len() - 1;
                                workspaces.analyses.insert(key, index);
                                index
                            }
                        }
                    }
                };
                self.runs[index].1 = Some(result);
            }
            Choice::Complete(index) => {
                let (analyse, result) = self.runs.remove(index);
                let (diagnostics, schema, early, without_database) =
                    workspaces.results[result.unwrap()].clone();
                let doc = workspaces.doc(&analyse.uri);
                let published = !self.superseded.contains(&analyse.run) && diagnostics.is_some();
                self.superseded.retain(|run| *run != analyse.run);
                self.completed[doc] += 1;
                if published {
                    self.ran_without[doc] = without_database;
                }
                let event = Event::Analysed {
                    slot: analyse.slot,
                    run: analyse.run,
                    diagnostics,
                    schema,
                    early,
                };
                self.step(event, workspaces);
            }
            Choice::Publish(index) => {
                let publish = self.in_flight.remove(index);
                self.receive(publish, workspaces);
                self.step(Event::Sent, workspaces);
            }
            Choice::AdvanceTo => {
                let deadline = self.next_deadline().unwrap();
                self.advance_to(deadline, workspaces);
                if self.poll_at == Some(deadline) {
                    self.poll(workspaces);
                } else {
                    self.step(Event::Timer, workspaces);
                }
            }
            Choice::DatabaseUp => self.database = true,
            Choice::Poll => self.poll(workspaces),
            Choice::Retry(index) if workspaces.faults.is_some() => {
                self.start_retry(index, workspaces).run();
            }
            // It finds the database.
            Choice::Retry(_) => {
                self.uses_database();
            }
            Choice::Read(index) if workspaces.faults.is_some() => {
                let request = self.requests[index].take().unwrap();
                if self.start_read(&request) {
                    let without_database = workspaces.read(&request);
                    self.answered(&request, without_database);
                }
            }
            Choice::Act(act) => self.act_with_faults(act, workspaces),
            Choice::Read(index) => {
                let request = self.requests[index].take().unwrap();
                // The workspace refuses a read of another generation before it needs the database.
                if request.read(self.workspace[request.doc].as_ref()).is_some() {
                    let without_database = !self.uses_database();
                    self.answered(&request, without_database);
                }
            }
        }
    }

    /// The database of every document, without [`faults`].
    const DATABASE: DatabaseId = DatabaseId(0);

    /// The version of its schema.
    fn schema(&self) -> SchemaVersion {
        SchemaVersion {
            database: Self::DATABASE,
            version: self.version,
        }
    }

    /// A run, request or retry needs the schema, as in the workspace: if it is missed, it has a new
    /// version once somebody finds the database. Whether this one does.
    fn uses_database(&mut self) -> bool {
        if !self.database {
            self.missed = true;
        } else if std::mem::take(&mut self.missed) {
            self.version += 1;
            self.changed = true;
        }
        self.database
    }

    /// Whether the session's task has a poll to do. A change that no open document is interested in
    /// waits until one is.
    fn is_changed(&self) -> bool {
        (self.changed || self.woken.load(Ordering::Relaxed)) && !self.interest.is_empty()
    }

    /// The retries that can return.
    fn retries_in_flight(&self) -> usize {
        let is_retried = self.missed && self.database && !self.interest.is_empty();
        self.retries + usize::from(is_retried)
    }

    /// When the session's timer fires.
    fn next_deadline(&self) -> Option<Duration> {
        self.core
            .next_deadline()
            .into_iter()
            .chain(self.poll_at)
            .min()
    }

    /// The session asks for the state of the databases.
    fn poll(&mut self, workspaces: &mut Workspaces) {
        self.changed = false;
        self.woken.store(false, Ordering::Relaxed);
        let schemas = match &mut workspaces.faults {
            Some(faults) => self.poll_live(faults),
            None if self.interest.is_empty() => Vec::new(),
            None => vec![SchemaState {
                schema: self.schema(),
                is_first: self.version == 0,
                is_failed: false,
            }],
        };
        self.step(Event::Schemas(schemas), workspaces);
    }

    /// `request` answered, without the database if `without_database`.
    fn answered(&mut self, request: &Request, without_database: bool) {
        self.answered_without[request.doc] |= without_database
            && self.client[request.doc].is_open
            && request.refreshes == self.refreshes;
    }

    /// #1371: whenever the server has nothing left to do and the database is up, no open document
    /// shows a request without it, nor a run without it. With [`faults`], whose settles compare
    /// every open document with a fresh workspace's (I5), only the requests are checked.
    fn check_checked_again(&self) {
        if !self.database {
            return;
        }
        for (doc, client) in self.client.iter().enumerate() {
            assert!(
                !client.is_open || !(self.ran_without[doc] || self.answered_without[doc]),
                "#1371: the database is back, but document {doc}, checked without it, isn't again"
            );
        }
    }

    /// Marks the runs in flight of `uri` as dropped, see [`World::superseded`].
    fn supersede(&mut self, uri: &Uri) {
        for (analyse, _) in &self.runs {
            if analyse.uri == *uri && !self.superseded.contains(&analyse.run) {
                self.superseded.push(analyse.run);
            }
        }
    }

    /// The task handles `message`.
    fn deliver(&mut self, message: Message, workspaces: &mut Workspaces) {
        let uri = |doc: usize| workspaces.uris[doc].clone();
        let event = match message {
            Message::Open { doc, text } => {
                self.handled_opens[doc] += 1;
                Event::DidOpen {
                    uri: uri(doc),
                    version: OPEN_VERSION,
                    text: text.to_string(),
                }
            }
            Message::Change { doc, version, text } => Event::DidChange {
                uri: uri(doc),
                version,
                text: text.to_string(),
            },
            Message::Save { doc } => Event::DidSave { uri: uri(doc) },
            Message::Close { doc } => {
                self.answered_without[doc] = false;
                Event::DidClose { uri: uri(doc) }
            }
            Message::Refresh => Event::Refresh,
            Message::Snapshot { request } => {
                let request = self.requests[request].as_mut().unwrap();
                let snapshot = self.core.snapshot(&uri(request.doc));
                assert!(snapshot.is_some(), "a request found its document closed");
                request.snapshot = snapshot;
                return;
            }
        };
        self.step(event, workspaces);
    }

    /// Steps the core with `event`, with the writes of the simulated workspace and the live one,
    /// and does its effects as the session's task would start them.
    fn step(&mut self, event: Event, workspaces: &mut Workspaces) {
        if let Event::DidChange { uri, .. } | Event::DidClose { uri } = &event {
            self.supersede(uri);
        }
        let logged = workspaces
            .faults
            .is_some()
            .then(|| Self::describe(&event, workspaces));
        let mut effects = Vec::new();
        let (workspace, written) = (&mut self.workspace, &mut self.written);
        let write = |write: Write| {
            let doc = workspaces.doc(write.uri());
            let text: Option<Arc<str>> = match &write {
                Write::Open { text, .. } | Write::Change { text, .. } => Some(text.as_str().into()),
                Write::Close { .. } => None,
            };
            *written += u64::from(text.is_some());
            let generation = match &workspaces.live {
                Some((live, key)) => Workspaces::write(live, *key, write),
                None => text.is_some().then_some(*written),
            };
            workspace[doc] = generation.zip(text);
            generation
        };
        self.core.step(self.now, event, write, &mut effects);
        if let Some(logged) = logged {
            let effects: Vec<String> = effects
                .iter()
                .map(|effect| match effect {
                    Effect::Analyse(analyse) => {
                        format!("run {} of {}", analyse.run, workspaces.doc(&analyse.uri))
                    }
                    Effect::Send { uri, version, .. } => {
                        format!("send {version:?} of {}", workspaces.doc(uri))
                    }
                    Effect::Recheck(database) => format!("recheck {database:?}"),
                    Effect::RefreshEditorFeatures => "refresh features".to_string(),
                })
                .collect();
            if self.log.len() == Self::LOG_MAX {
                self.log.pop_front();
            }
            self.log
                .push_back(format!("{:?}: {logged} -> {effects:?}", self.now));
        }
        for effect in effects {
            match effect {
                Effect::Analyse(analyse) => {
                    self.supersede(&analyse.uri);
                    self.runs.push((analyse, None));
                }
                Effect::Send {
                    uri,
                    version,
                    diagnostics,
                } => {
                    let doc = workspaces.doc(&uri);
                    // A clear sent while the document is open again is the earlier open's.
                    let reopened = version.is_none() && self.core.snapshot(&uri).is_some();
                    self.in_flight.push(Publish {
                        doc,
                        open: self.handled_opens[doc] - u32::from(reopened),
                        version,
                        diagnostics,
                    });
                }
                Effect::Recheck(database) => {
                    if let Some(faults) = &workspaces.faults {
                        faults.recheck(database);
                    }
                    self.changed = true;
                }
                Effect::RefreshEditorFeatures => {
                    self.answered_without.fill(false);
                    self.refreshes += 1;
                }
            }
        }
        let databases = self.core.databases();
        if databases != self.interest {
            self.interest = databases;
            self.changed = true;
        }
        if self.polls_at_once && self.is_changed() {
            self.poll(workspaces);
        }
        for (doc, uri) in workspaces.uris.iter().enumerate() {
            let snapshot = self.core.snapshot(uri).map(|doc| doc.generation);
            let file = self.workspace[doc]
                .as_ref()
                .map(|(generation, _)| Some(*generation));
            assert_eq!(
                snapshot, file,
                "document {doc} has another generation in the session than in the workspace"
            );
        }
        if let Some(faults) = &mut workspaces.faults {
            faults.check_core(&workspaces.live.as_ref().unwrap().0);
        }
    }

    /// The client receives `publish`, whose diagnostics are those of a fresh analysis of their
    /// version's text.
    fn receive(&mut self, publish: Publish, workspaces: &mut Workspaces) {
        let Publish {
            doc,
            open,
            version,
            diagnostics,
        } = publish;
        let sorted = ClientDocument::sorted(&diagnostics);
        let params = PublishDiagnosticsParams {
            uri: workspaces.uris[doc].clone(),
            diagnostics,
            version,
        };
        let linter = self.linter;
        let checked = self.client[doc].check_published(doc, Some(open), params);
        // With faults, what a run found depends on the database and the settings when it ran;
        // the settles compare what the client shows with a fresh analysis.
        if let Some(text) = checked.filter(|_| workspaces.faults.is_none()) {
            let matches = [linter, !linter]
                .into_iter()
                .any(|linter| workspaces.fresh(doc, &text.0, linter) == sorted);
            assert!(
                matches,
                "the diagnostics of version {version:?} of document {doc} aren't those of its \
                 text {text:?}: {sorted:?}"
            );
        }
    }

    /// Whether the server has nothing left to do.
    fn is_quiescent(&self) -> bool {
        self.messages.is_empty()
            && self.runs.is_empty()
            && self.in_flight.is_empty()
            && self.next_deadline().is_none()
            && !self.is_changed()
            && self.retries_in_flight() == 0
            && self.requests.iter().all(Option::is_none)
    }

    /// I5: the client shows what a fresh workspace finds for its texts, and the clear of every
    /// time a closed document was open.
    fn check_converged(&mut self, workspaces: &mut Workspaces) {
        self.check_checked_again();
        for (doc, slot) in self.client.iter().enumerate() {
            let expected = slot
                .open()
                .map(|document| workspaces.fresh(doc, &document.text().0, self.linter));
            slot.check_settled(doc, expected);
            assert!(
                slot.is_open || slot.opened.is_empty(),
                "a time closed document {doc} was open isn't cleared"
            );
        }
    }

    /// Explores every order of a session on one document: two opens, changes up to
    /// `max_version`, one configuration change and one request. Returns the states visited.
    fn explore(bounds: Bounds) -> usize {
        let mut workspaces = Workspaces::new(1, false);
        let mut world = World::new(1);
        world.database = !bounds.database;
        world.polls_at_once = !bounds.database;
        let mut seen = FxHashSet::from_iter([world.fingerprint()]);
        let mut stack = vec![world];
        while let Some(mut world) = stack.pop() {
            let server = world.server_choices();
            if server.is_empty() {
                world.checked(|world| world.check_converged(&mut workspaces));
            }
            let mut choices: Vec<_> = server
                .into_iter()
                .chain(world.client_choices(bounds))
                .collect();
            // The last choice takes the world itself.
            let last = choices.pop();
            let mut successor = |mut next: World, choice| {
                next.apply(choice, &mut workspaces);
                if seen.insert(next.fingerprint()) {
                    assert!(seen.len() <= STATES_MAX, "more than {STATES_MAX} states");
                    stack.push(next);
                }
            };
            for choice in choices {
                successor(world.clone(), choice);
            }
            if let Some(choice) = last {
                successor(world, choice);
            }
        }
        seen.len()
    }

    /// Runs the session of `seed` on three documents against a live workspace, in an order that
    /// the seed picks.
    fn run_random(seed: u64) {
        let mut random = SplitMix64(seed);
        let bytes: Vec<u8> = (0..1024).map(|_| random.next() as u8).collect();
        let session = Session::generate(&mut Unstructured::new(&bytes), true).unwrap();
        let mut workspaces = Workspaces::new(DOCUMENTS, true);
        let mut world = World::new(DOCUMENTS);
        let mut actions = session.actions.into_iter();
        let mut steps = 0;
        loop {
            let choices = world.server_choices();
            let act = choices.is_empty() || random.next().is_multiple_of(3);
            if act {
                let Some(action) = actions.next() else {
                    if choices.is_empty() {
                        break;
                    }
                    world.apply(random.pick(&choices), &mut workspaces);
                    continue;
                };
                if matches!(action, Action::Settle) {
                    while !world.is_quiescent() {
                        let choice = random.pick(&world.server_choices());
                        world.apply(choice, &mut workspaces);
                    }
                    world.checked(|world| world.check_converged(&mut workspaces));
                } else {
                    world.act(action, &workspaces);
                }
                continue;
            }
            steps += 1;
            assert!(steps <= RANDOM_STEPS_MAX, "the server never settles");
            world.apply(random.pick(&choices), &mut workspaces);
        }
        world.checked(|world| world.check_converged(&mut workspaces));
    }

    /// The client does `action` of a generated session. A document is picked among the open
    /// ones, modulo their number, as in the simulation.
    fn act(&mut self, action: Action, workspaces: &Workspaces) {
        let pick = |document: usize| DocumentSlot::pick(&self.client, document);
        match action {
            Action::Open { slot, text } if !self.client[slot % DOCUMENTS].is_open => {
                self.open(slot % DOCUMENTS, text.into());
            }
            Action::Edit {
                document,
                start,
                length,
                text,
            } => {
                if let Some(doc) = pick(document) {
                    let current = self.client[doc].open().unwrap().text();
                    let (_, edited) = current.edit(start, length, &text);
                    self.change(doc, edited.0.into());
                }
            }
            Action::Replace { document, text } => {
                if let Some(doc) = pick(document) {
                    self.change(doc, text.into());
                }
            }
            Action::Save { document } => {
                if let Some(doc) = pick(document) {
                    self.send(Message::Save { doc });
                }
            }
            Action::Close { document } => {
                if let Some(doc) = pick(document) {
                    self.close(doc);
                }
            }
            Action::Request { document, .. } => {
                if let Some(doc) = pick(document) {
                    self.request(doc);
                }
            }
            Action::Configure(Setting::Linter(enabled)) => self.configure(enabled, workspaces),
            Action::SetDatabase(fault) => self.database = matches!(fault, DatabaseFault::None),
            Action::ReloadConfiguration => self.send(Message::Refresh),
            _ => {}
        }
    }
}

/// The races the server had, and the rule of [`SessionState`] that closes each. Reverting a rule
/// fails the explorations below (checked when the TLA+ model of the same races was deleted):
/// - #760: a run that finished after its document closed published for the closed document. A run
///   publishes only while its document is open.
/// - #1008: a reopen repeated the version, so a run of the closed document passed as current. A
///   run compares the document's generation, which never repeats.
/// - #1266, first fix: the session and the workspace took a change one after the other, so a run
///   read a newer text than its version. A step applies its workspace writes itself.
/// - #1266, second fix, #1477 and #1496: a publish was overtaken by a close, or by a close, a
///   reopen and a close, which cleared in the wrong order or twice. One publish is in flight, and
///   a document has one waiting, which a newer one replaces.
/// - #1420: a run that started before a settings change published after the newer run. Only the
///   current run of a document publishes.
/// - #1487 and #1489: a request answered for a closed document, or found it open without its file.
///   A request reads the generation of its snapshot, which the workspace has exactly while the
///   document is open in that state.
/// - #1503: a request converted the offsets of a text that a change gave the workspace after its
///   snapshot with the snapshot's line index. The workspace refuses a read of another generation.
/// - #1371: a document checked while the database was down wasn't checked again once it was back.
///   The schema has a new version then, and a document whose last run began with another one runs
///   again.
/// - #1692: with two databases, one down, the return of the other checked every document again,
///   which checked the first's without it again, for as long as it stayed down. Each database has
///   its own version.
#[cfg(test)]
mod tests {
    use super::{Bounds, World};

    /// The number of random sessions, without `PGLS_RANDOM_SESSIONS`.
    const RANDOM_SESSIONS_DEFAULT: u64 = 256;

    fn explore(bounds: Bounds) {
        let start = std::time::Instant::now();
        let states = World::explore(bounds);
        println!("{bounds:?}: {states} states in {:?}", start.elapsed());
    }

    /// Two opens, versions up to 2, a configuration change.
    #[test]
    fn every_order_of_the_models_session() {
        explore(Bounds {
            opens: 2,
            version: 2,
            configure: true,
            request: false,
            database: false,
        });
    }

    /// A request instead of the configuration change.
    #[test]
    fn every_order_of_a_session_with_a_request() {
        explore(Bounds {
            opens: 2,
            version: 2,
            configure: false,
            request: true,
            database: false,
        });
    }

    /// #1371: a request, and the database, which is down at first and comes back.
    #[test]
    fn every_order_of_a_session_whose_database_comes_back() {
        explore(Bounds {
            opens: 1,
            version: 2,
            configure: false,
            request: true,
            database: true,
        });
    }

    /// Both: 8.7M states, a minute in a release build.
    #[test]
    #[ignore]
    fn every_order_of_a_session_with_a_request_and_a_configuration_change() {
        explore(Bounds {
            opens: 2,
            version: 2,
            configure: true,
            request: true,
            database: false,
        });
    }

    #[test]
    fn random_orders_of_generated_sessions() {
        let sessions = std::env::var("PGLS_RANDOM_SESSIONS")
            .ok()
            .and_then(|sessions| sessions.parse().ok())
            .unwrap_or(RANDOM_SESSIONS_DEFAULT);
        for seed in 0..sessions {
            if let Err(panic) = std::panic::catch_unwind(|| World::run_random(seed)) {
                eprintln!("seed {seed}");
                std::panic::resume_unwind(panic);
            }
        }
    }
}
