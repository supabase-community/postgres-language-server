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
//! - #1371: a probe of a document that finds its database after a request of the document didn't
//!   comes with a refresh: the document is checked again and the client requests inlay hints and
//!   semantic tokens again. Whenever the server has nothing left to do and the last probe found
//!   the database, no open document shows a run or a request without it.
//! - #1692: a probe checks again only its own document, and only if something of it was checked
//!   without its database since it was last checked again: a run, a request or a probe of it that
//!   didn't find the database. So a database that stays down checks nothing again endlessly.
//!
//! The database is not real: whether a run or request finds it is the choice of when it goes down
//! or comes back. A run that doesn't find it backs the workspace off, so the probe after it
//! doesn't find it either, as the workspace's backoff guarantees, and says so, as the workspace's
//! run does. A request's backoff may expire before the next probe, so a request doesn't.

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
use std::time::Duration;

use arbitrary::Unstructured;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::{PartialConfiguration, PartialLinterConfiguration};
use pgls_fs::PgLSPath;
use pgls_line_index::{LineIndex, PositionEncoding, WideEncoding};
use pgls_workspace::Workspace;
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
use crate::session_state::{
    Analyse, Effect, Event, Found, PROBES_IN_FLIGHT_MAX, SessionState, Write,
};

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
    /// A request of `doc` answered without the database, because its catalog was still loading if
    /// `loading`.
    AnsweredWithoutDatabase {
        doc: usize,
        loading: bool,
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
    /// A probe in flight finds its database reachable or not.
    Probed(usize),
    /// A look at the schema in flight answers.
    SchemaChecked(usize),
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
    results: Vec<Found>,
    /// The index of the result of a run of the exhaustive exploration, by what it depends on.
    analyses: FxHashMap<AnalysisKey, usize>,
}

/// What the result of a run of the exhaustive exploration depends on, see
/// [`Workspaces::analyses`].
#[derive(PartialEq, Eq, Hash)]
struct AnalysisKey {
    /// The text that the workspace holds, if it has the document.
    file: Option<Arc<str>>,
    linter: bool,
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
    fn scratch_run(&self, analyse: &Analyse, file: Option<&str>, linter: bool) -> Found {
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
        analyse.execute(&**workspace, *key)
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
        if self.faults.is_some() {
            // Loads the catalog, so that the run finds it.
            let _ = Self::probe_with(workspace, *project_key, 0, &self.uris[doc]);
        }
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
                    let key = Self::project_key(workspace, *project_key, &analyse.uri);
                    let found = analyse.execute(&**workspace, key);
                    assert!(!found.provisional, "a fresh analysis has the catalog");
                    let analysed = Event::Analysed {
                        slot: analyse.slot,
                        run: analyse.run,
                        found,
                    };
                    core.step(Duration::ZERO, analysed, write, &mut next);
                    effects.extend(next.drain(..));
                }
                Effect::Send { diagnostics, .. } => {
                    published = Some(ClientDocument::sorted(&diagnostics));
                }
                Effect::Probe { .. }
                | Effect::CheckSchema { .. }
                | Effect::RefreshEditorFeatures => {}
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
    /// Whether a run didn't find the database since the last probe, which then doesn't find it
    /// either.
    backoff: bool,
    /// The probes in flight, the documents whose databases they check, and with [`faults`] which
    /// database that is.
    probes: Vec<(usize, Uri, Option<usize>)>,
    /// The looks at the schema in flight: like `probes`, with the session's number of the database.
    checking: Vec<(u64, Uri, Option<usize>)>,
    /// Whether a probe finds the database as soon as it starts: when the database can't go
    /// down, the order of the probes only multiplies the states.
    probes_at_once: bool,
    /// Whether something of each document was checked without its database since it was last
    /// checked again: a run or a request that didn't find it, or a probe of the document that
    /// didn't (#1692).
    unrefreshed: Vec<bool>,
    /// Whether the newest run of each document whose diagnostics the session published didn't
    /// find the database.
    ran_without: Vec<bool>,
    /// Whether the diagnostics that the session published last of each document are provisional.
    /// If the probe after them doesn't find the database, the document is checked again.
    provisional: Vec<bool>,
    /// The runs in flight whose diagnostics the session drops: a newer run of their document
    /// started, or it changed or closed since.
    superseded: Vec<u64>,
    /// Whether a request of each open document answered without the database since the client
    /// last requested inlay hints and semantic tokens again.
    answered_without: Vec<bool>,
    /// Whether the last probe found the database.
    probed: bool,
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
            backoff: false,
            probes: Vec::new(),
            checking: Vec::new(),
            probes_at_once: false,
            unrefreshed: vec![false; documents],
            ran_without: vec![false; documents],
            provisional: vec![false; documents],
            superseded: Vec::new(),
            answered_without: vec![false; documents],
            probed: false,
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
                    (r.doc, &r.text, generation)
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
        (self.database, self.backoff, &self.probes).hash(&mut state);
        self.checking.hash(&mut state);
        let ran_without = (&self.ran_without, &self.provisional);
        let checked_without = (&self.unrefreshed, ran_without, &self.answered_without);
        (checked_without, self.probed).hash(&mut state);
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
            Event::Analysed { slot, run, found } => {
                format!(
                    "run {run} in slot {slot} found {:?} without database {} provisional {}",
                    found.diagnostics.as_ref().map(Vec::len),
                    found.without_database,
                    found.provisional
                ) + &format!(" catalog {:?}", found.catalog)
            }
            Event::Sent => "sent".to_string(),
            Event::Probed {
                probe,
                reachable,
                retry_after,
            } => format!("probe {probe} found reachable {reachable} retry {retry_after:?}"),
            Event::SchemaChecked {
                database,
                catalog,
                retry_after,
            } => format!("schema of {database:x} checked {catalog:?} retry {retry_after:?}"),
            Event::AnsweredWithoutDatabase { uri } => {
                format!("answered without the database {}", doc(uri))
            }
            Event::AnsweredWhileLoading { uri } => {
                format!("answered while the catalog loads {}", doc(uri))
            }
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
        if self.core.next_deadline().is_some() {
            choices.push(Choice::AdvanceTo);
        }
        choices.extend((0..self.probes.len()).map(Choice::Probed));
        choices.extend((0..self.checking.len()).map(Choice::SchemaChecked));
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
                // What the database adds to the diagnostics isn't simulated, only that the run
                // says that it didn't find it.
                let without_database = !self.reaches_database();
                self.backoff |= without_database;
                let analyse = &self.runs[index].0;
                let doc = workspaces.doc(&analyse.uri);
                let result = match &workspaces.live {
                    Some((live, key)) => {
                        let key = Workspaces::project_key(live, *key, &analyse.uri);
                        let mut result = analyse.execute(&**live, key);
                        result.without_database |= without_database;
                        workspaces.results.push(result);
                        workspaces.results.len() - 1
                    }
                    None => {
                        let file = self.workspace[doc].as_ref().map(|(_, text)| text.clone());
                        let key = AnalysisKey {
                            file,
                            linter: self.linter,
                            without_database,
                        };
                        match workspaces.analyses.get(&key) {
                            Some(&result) => result,
                            None => {
                                let file = key.file.as_deref();
                                let mut result = workspaces.scratch_run(analyse, file, self.linter);
                                result.without_database |= without_database;
                                workspaces.results.push(result);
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
                let found = workspaces.results[result.unwrap()].clone();
                let doc = workspaces.doc(&analyse.uri);
                let published =
                    !self.superseded.contains(&analyse.run) && found.diagnostics.is_some();
                self.superseded.retain(|run| *run != analyse.run);
                self.unrefreshed[doc] |= found.without_database || found.provisional;
                if published {
                    self.ran_without[doc] = found.without_database || found.provisional;
                    self.provisional[doc] = found.provisional;
                }
                let event = Event::Analysed {
                    slot: analyse.slot,
                    run: analyse.run,
                    found,
                };
                self.step(event, workspaces);
            }
            Choice::Publish(index) => {
                let publish = self.in_flight.remove(index);
                self.receive(publish, workspaces);
                self.step(Event::Sent, workspaces);
            }
            Choice::AdvanceTo => {
                let deadline = self.core.next_deadline().unwrap();
                self.advance_to(deadline, workspaces);
                self.step(Event::Timer, workspaces);
            }
            Choice::DatabaseUp => self.database = true,
            Choice::Probed(index) if workspaces.faults.is_some() => {
                let (probe, uri, _) = self.probes.remove(index);
                let probed = workspaces.probe(probe, &uri);
                self.probed_with(&uri, probed, workspaces);
            }
            Choice::SchemaChecked(index) => {
                let (database, uri, _) = self.checking.remove(index);
                let checked = workspaces.check_schema(&uri, database);
                self.schema_checked(checked, workspaces);
            }
            Choice::Read(index) if workspaces.faults.is_some() => {
                let request = self.requests[index].take().unwrap();
                if self.start_read(&request) {
                    let without_database = workspaces.read(&request);
                    self.read_with(&request, without_database);
                }
            }
            Choice::Act(act) => self.act_with_faults(act, workspaces),
            Choice::Probed(index) => {
                let (probe, uri, _) = self.probes.remove(index);
                let reachable = self.database && !std::mem::take(&mut self.backoff);
                let probed = Event::Probed {
                    probe,
                    reachable,
                    retry_after: None,
                };
                self.probed_with(&uri, probed, workspaces);
            }
            Choice::Read(index) => {
                let request = self.requests[index].take().unwrap();
                let doc = request.doc;
                // The workspace refuses a read of another generation before it needs the database.
                if request.read(self.workspace[doc].as_ref()).is_some() && !self.reaches_database()
                {
                    self.send(Message::AnsweredWithoutDatabase {
                        doc,
                        loading: false,
                    });
                }
            }
        }
    }

    /// Whether a run or request finds the database now.
    fn reaches_database(&self) -> bool {
        self.database && !self.backoff
    }

    /// #1371: once a probe of `doc` found its database, no request of `doc` that answered
    /// without it is left.
    fn check_refreshed(&self, doc: usize) {
        assert!(
            !(self.probed && self.answered_without[doc]),
            "#1371: the database of document {doc} is back, but a request without it isn't checked again"
        );
    }

    /// #1371: whenever the server has nothing left to do and the last probe found the database,
    /// no open document shows a request without it, nor, with `runs`, a run without it. With
    /// [`faults`], whose settles compare every open document with a fresh workspace's (I5), only
    /// the requests are checked.
    fn check_checked_again(&self, runs: bool) {
        if !self.probed || self.backoff {
            return;
        }
        for (doc, client) in self.client.iter().enumerate() {
            let ran_without = runs && self.ran_without[doc];
            assert!(
                !client.is_open || !(ran_without || self.answered_without[doc]),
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
            Message::AnsweredWithoutDatabase { doc, loading } => {
                // Only the client's requests are answered again after a load.
                self.unrefreshed[doc] |= !loading;
                self.answered_without[doc] |= self.core.snapshot(&uri(doc)).is_some();
                let uri = uri(doc);
                match loading {
                    true => Event::AnsweredWhileLoading { uri },
                    false => Event::AnsweredWithoutDatabase { uri },
                }
            }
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
    /// and does its effects as the session's task would start them. Returns the documents whose
    /// runs it started.
    fn step(&mut self, event: Event, workspaces: &mut Workspaces) -> Vec<usize> {
        let refresh = matches!(event, Event::Refresh);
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
                    Effect::CheckSchema { uri, .. } => {
                        format!("check the schema of {}", workspaces.doc(uri))
                    }
                    Effect::Probe { probe, uri } => {
                        format!("probe {probe} of {}", workspaces.doc(uri))
                    }
                    Effect::RefreshEditorFeatures => "refresh features".to_string(),
                })
                .collect();
            if self.log.len() == Self::LOG_MAX {
                self.log.pop_front();
            }
            self.log
                .push_back(format!("{:?}: {logged} -> {effects:?}", self.now));
        }
        let mut started = Vec::new();
        for effect in effects {
            match effect {
                Effect::Analyse(analyse) => {
                    let doc = workspaces.doc(&analyse.uri);
                    self.supersede(&analyse.uri);
                    if refresh {
                        self.unrefreshed[doc] = false;
                    }
                    started.push(doc);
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
                Effect::Probe { probe, uri } => {
                    assert!(
                        self.probes.iter().all(|(id, ..)| *id != probe),
                        "two probes in flight have the same number"
                    );
                    let doc = workspaces.doc(&uri);
                    let faults = workspaces.faults.as_ref();
                    let database = faults.and_then(|faults| faults.database_of(doc));
                    self.probes.push((probe, uri, database));
                    assert!(self.probes.len() <= PROBES_IN_FLIGHT_MAX);
                }
                Effect::CheckSchema { uri, database } => {
                    assert!(
                        self.checking.iter().all(|(other, ..)| *other != database),
                        "two looks at the schema of a database are in flight"
                    );
                    let doc = workspaces.doc(&uri);
                    let faults = workspaces.faults.as_ref();
                    let index = faults.and_then(|faults| faults.database_of(doc));
                    self.checking.push((database, uri, index));
                }
                Effect::RefreshEditorFeatures => self.answered_without.fill(false),
            }
        }
        if self.probes_at_once
            && let Some((probe, uri, _)) = self.probes.pop()
        {
            let probed = Event::Probed {
                probe,
                reachable: true,
                retry_after: None,
            };
            self.probed_with(&uri, probed, workspaces);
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
        started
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
            && self.core.next_deadline().is_none()
            && self.probes.is_empty()
            && self.checking.is_empty()
            && self.requests.iter().all(Option::is_none)
    }

    /// I5: the client shows what a fresh workspace finds for its texts, and the clear of every
    /// time a closed document was open.
    fn check_converged(&mut self, workspaces: &mut Workspaces) {
        self.check_checked_again(workspaces.faults.is_none());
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
        world.probes_at_once = !bounds.database;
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
///   A probe of a document that finds its database checks the document again if something of it
///   was checked without the database, and probes the other documents that were.
/// - #1692: with two databases, one down, a probe that found the other checked every document
///   again, which checked the first's without it again, for as long as it stayed down. A probe
///   checks again only its own document.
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
