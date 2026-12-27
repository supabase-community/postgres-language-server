//! The open documents of a session, their diagnostics runs and what is published for them, as
//! plain data that one task owns and changes one event at a time ([`SessionState::step`]).
//!
//! A step decides everything about an event at once: whether a run's diagnostics are current,
//! what the client gets next, and how the workspace's documents change. The step writes the
//! workspace itself, so the workspace has a file exactly while its document is open here, and
//! keeps the generation that the workspace gave the text: a document's state and the workspace's
//! content are the same one, and a run whose document changed or closed since it started is
//! never published. Nothing else writes the file of an open document: the `pgls/*` requests that
//! write files are refused for one ([`SessionState::has_open`]). The publishes leave in the order
//! the steps decided on, one at a time, and a document has at most one waiting: a newer one
//! replaces it.
//!
//! The task that owns the state does the effects of a step (`Session::run_core`); the simulation
//! tests do them in an order of their choosing. The state reads no clock: each step gets the time
//! since the session started, and [`SessionState::next_deadline`] tells when to send
//! [`Event::Timer`].

use std::collections::VecDeque;
use std::hash::Hasher;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pgls_analyse::RuleCategoriesBuilder;
use pgls_fs::PgLSPath;
use pgls_line_index::{LineIndex, PositionEncoding};
use pgls_workspace::Workspace;
use pgls_workspace::WorkspaceError;
use pgls_workspace::catalog_wait;
use pgls_workspace::features::diagnostics::{
    CheckDatabaseConnectionResult, PullFileDiagnosticsParams,
};
use pgls_workspace::workspace::{ChangeFileParams, CloseFileParams, OpenFileParams, ProjectKey};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use tower_lsp_server::ls_types::{self as lsp, Uri};
use tracing::{debug, error};

use crate::documents::Document;
use crate::session::{DebounceDurations, document_path};
use crate::utils;

/// The most probes of a document in a row after a backoff that find its database unreachable, see
/// [`Slot::retry`]. The workspace's backoffs start at 5 seconds and double up to a minute, so the
/// retries cover about five minutes (5 + 10 + 20 + 40 + 4 × 60 seconds). The workspace backs off
/// each database, so the probes of the documents of one database make one connection attempt per
/// backoff together. A database that stays down longer is checked again on the next edit, save,
/// settings reload or request, as without the retries.
///
/// A database that refuses connections has no such limit, see [`Event::Refused`]: the interval at
/// which the workspace tries it again bounds the attempts per minute, and a close of its
/// documents ends them.
const PROBE_RETRIES_MAX: u32 = 8;

/// How long the documents of an address that refuses connections leave the probe to one of them,
/// see [`Slot::refused_by`]. Its answer says when they are due next; without one, e.g. because its
/// document was closed, the next document probes after this. As long as the workspace waits
/// between two attempts, so nothing is probed more often than that.
const REFUSED_PROBE_WAIT: Duration = Duration::from_secs(2);

/// The most probes in flight, each of another database or from before a refresh, see
/// [`SessionState::probes`]. A probe holds two threads while it waits for its database, so that's
/// up to 32. If this many don't answer, the documents of another database are checked again only
/// once one of them timed out.
pub(crate) const PROBES_IN_FLIGHT_MAX: usize = 16;

/// The most documents whose probe waits for one in flight, see [`SessionState::waiting`]. Beyond
/// that the oldest is dropped, and its document is checked again on its next run.
const PROBES_WAITING_MAX: usize = 256;

/// How many times as long as its last run a change of a document waits before its run starts,
/// within [`DebounceDurations::diagnostics_min`] and [`DebounceDurations::diagnostics_max`], see
/// [`SessionState::debounce_of`]. While someone types steadily, at most about a third of the
/// time goes to runs of text that the next keystroke replaces.
const DIAGNOSTICS_DEBOUNCE_FACTOR: u32 = 2;

/// See the module documentation.
#[derive(Clone)]
pub(crate) struct SessionState {
    /// The documents by their index, see [`SessionState::by_uri`]. Each lives until it is closed,
    /// its clear is sent and no run of it is in flight; then its index is reused.
    slots: Vec<Slot>,
    /// The indexes of `slots` that are free.
    free: Vec<u32>,
    /// The index of each document in `slots`.
    by_uri: FxHashMap<Uri, u32>,
    /// The number of the next diagnostics run.
    next_run: u64,
    /// The documents with a publish waiting, oldest first, each once.
    outbox: VecDeque<u32>,
    /// Whether a publish is on its way to the client, see [`Event::Sent`].
    sending: bool,
    /// The probes in flight, see [`Effect::Probe`]: one at a time for each database, so that one
    /// that doesn't answer holds back only its own documents, and at most
    /// [`PROBES_IN_FLIGHT_MAX`].
    probes: Vec<Probe>,
    /// The documents whose database is probed after a probe in flight, oldest first, at most
    /// [`PROBES_WAITING_MAX`]: one for each database, as the answer is for all of its documents, and
    /// each document whose database isn't known yet.
    waiting: VecDeque<Uri>,
    debounce: DebounceDurations,
    encoding: PositionEncoding,
}

/// A probe in flight, see [`Effect::Probe`].
#[derive(Clone, Hash)]
struct Probe {
    id: usize,
    uri: Uri,
    /// The [`Slot::database`] of the document when the probe started, `None` after a refresh: the
    /// probe may be of a database that the settings gave the document before, or one they gave it
    /// since. It then holds back no document whose run found out its database, and its answer isn't
    /// for them.
    database: Option<u64>,
}

impl Probe {
    /// Whether the answer is for the document of `s`: it has the database of the probe, or it is the
    /// one that asked, before a run found out which one it has.
    fn answers(&self, s: &Slot) -> bool {
        self.database == s.database && (self.database.is_some() || self.uri == s.uri)
    }
}

#[derive(Clone)]
struct Slot {
    uri: Uri,
    open: bool,
    /// The database that the last run of the document used, see `PullDiagnosticsResult::database`.
    /// `None` if it has none, and until a run after an open or a refresh, which may give it
    /// another. Every run is followed by a probe, so one that started before with `None` holds
    /// nothing back for longer.
    database: Option<u64>,
    /// The current state of the document, or the last one if it is closed.
    doc: Document,
    /// The current run of the document. A run that another replaced publishes nothing.
    run: Option<Run>,
    /// When the debounced run that an edit asked for starts, see [`Event::Timer`].
    wanted: Option<Duration>,
    /// The version and diagnostics the client gets next for the document, no version and none
    /// for the clear of a close. It is in the outbox exactly when it is `Some`.
    pending: Option<(Option<i32>, Vec<lsp::Diagnostic>)>,
    /// The version and [`fingerprint`] of the diagnostics that were published last, or wait to be.
    /// A provisional run that finds them again publishes nothing: another run follows it.
    shown: Option<(Option<i32>, u64)>,
    /// When the database of the document is probed again, after a probe of it found it
    /// unreachable: once the workspace's backoff of the database ends, so that a document checked
    /// without it is checked again when it is back, also if nothing else happens until then. Only
    /// while the document is open and something was checked without the database since the last
    /// refresh: a close or a refresh (after every settings reload) drops it, and a probe of the
    /// document that finds the database ends it. A workspace that doesn't say when it retries
    /// (`retry_after_ms`) gets no retry, as before.
    retry: Option<Duration>,
    /// The address that refused the connection in the probe that set `retry`. One probe checks the
    /// address for all of its documents, and once it finds the database, probes the others.
    refused_by: Option<String>,
    /// The probes of `retry` in a row, at most [`PROBE_RETRIES_MAX`]. Any other probe of the
    /// document, e.g. after a run, starts the count again.
    retries: u32,
    /// Whether diagnostics, inlay hints or semantic tokens of the document were computed while
    /// its database was unreachable, or the diagnostics while its catalog was still loading, so
    /// without it. Once a probe of the document finds its
    /// database, the document is checked again (#1371). Per document, not per session: the
    /// documents of another database that is down would otherwise be checked again after every
    /// probe of a database that is up, and mark the session again (#1692).
    checked_without_database: bool,
    /// Whether a request of the document, for inlay hints or semantic tokens, was answered while
    /// the catalog of its database was loading. Once a probe of the document finds it, the client
    /// is asked to request them again. A request can race the load, whose arrival checks the
    /// document again itself, so this doesn't.
    answered_while_loading: bool,
    /// Whether the diagnostics of the document are provisional, see [`Found::provisional`]. If the
    /// probe after them doesn't find the database, the document is checked again to add what they
    /// left out for the catalog that didn't come.
    provisional: bool,
    /// Whether the last run of the document had its database, see [`Analyse::load_ahead`].
    found_database: bool,
    /// How long the last finished run of the document took, from its start until its result
    /// came back, see [`SessionState::debounce_of`]. `None` until a run finished.
    analysis: Option<Duration>,
}

impl Slot {
    /// Whether the client shows something of the document that its database would change.
    fn lacks_database(&self) -> bool {
        self.checked_without_database || self.answered_while_loading
    }

    /// The document is checked and its requests are answered again, or it's closed.
    fn forget_database(&mut self) {
        self.checked_without_database = false;
        self.answered_while_loading = false;
        self.provisional = false;
        self.found_database = false;
        self.database = None;
    }
}

#[derive(Clone, Copy)]
struct Run {
    id: u64,
    /// The generation of the document that the run analyses.
    generation: Option<u64>,
    /// When the run started, the time since the session started.
    started: Duration,
}

/// What happens to the session, in the order the task handles it.
pub(crate) enum Event {
    DidOpen {
        uri: Uri,
        version: i32,
        text: String,
    },
    /// A `didChange`, with the whole new text.
    DidChange {
        uri: Uri,
        version: i32,
        text: String,
    },
    /// A `didSave`: a document checked without its database is probed again, also once its
    /// probes after a backoff stopped (see [`PROBE_RETRIES_MAX`]).
    DidSave {
        uri: Uri,
    },
    DidClose {
        uri: Uri,
    },
    /// The time of [`SessionState::next_deadline`] came: the debounced runs that are due start.
    Timer,
    /// The diagnostics of every document may have changed: the settings were loaded, the schema
    /// was invalidated or a statement was executed.
    Refresh,
    /// The run `run` of [`Effect::Analyse`] finished, with the diagnostics it found, or none if
    /// it failed or a change stopped it. The step converts them with the line index of the
    /// document once it knows that the document's generation is still the run's: only the steps
    /// change the workspace's text of an open document, each with a new generation, so the run
    /// read the text of that line index. A document closed and opened again can have the version
    /// of the run, but another text.
    Analysed {
        slot: u32,
        run: u64,
        found: Found,
    },
    /// The publish of the last [`Effect::Send`] was written to the client.
    Sent,
    /// The [`Effect::Probe`] `probe` found the database reachable or not, and if not, in how long
    /// the workspace tries it again.
    Probed {
        probe: usize,
        reachable: bool,
        retry_after: Option<Duration>,
    },
    /// The [`Effect::Probe`] in flight found that the database at `address` refuses connections, and
    /// that the workspace tries it again in `retry_after`. Like an unreachable one, but it's probed for as
    /// long as the document is open: a refusal costs a round trip, and the database is usually
    /// one that isn't started yet.
    Refused {
        probe: usize,
        address: String,
        retry_after: Duration,
    },
    /// A request of `uri` found the database unreachable, and answered without it.
    AnsweredWithoutDatabase {
        uri: Uri,
    },
    /// A request of `uri` found the catalog of the database still loading, and answered without
    /// it.
    AnsweredWhileLoading {
        uri: Uri,
    },
}

impl Event {
    /// The [`Event::Probed`] or [`Event::Refused`] of what the check of the connection of a probe
    /// returned. A check that failed finds the database unreachable, and so does a workspace that
    /// doesn't say when it retries (`retry_after_ms`), without a time to probe again.
    pub(crate) fn probed(
        probe: usize,
        checked: Result<CheckDatabaseConnectionResult, WorkspaceError>,
    ) -> Self {
        match checked {
            Ok(connection) => {
                let retry_after = connection.retry_after_ms.map(Duration::from_millis);
                match (connection.refused_by, retry_after) {
                    (Some(address), Some(retry_after)) => Event::Refused {
                        probe,
                        address,
                        retry_after,
                    },
                    _ => Event::Probed {
                        probe,
                        reachable: connection.errors.is_empty(),
                        retry_after,
                    },
                }
            }
            Err(_) => Event::Probed {
                probe,
                reachable: false,
                retry_after: None,
            },
        }
    }
}

/// What a diagnostics run found.
#[derive(Clone, Debug, Default)]
pub(crate) struct Found {
    /// `None` if the run failed or a change stopped it.
    pub(crate) diagnostics: Option<Vec<pgls_diagnostics::serde::Diagnostic>>,
    /// Whether the run couldn't use the database of its settings, see
    /// `PullDiagnosticsResult::without_database`.
    pub(crate) without_database: bool,
    /// Whether the catalog of the database was still loading, so that the diagnostics are only
    /// those that don't depend on it, or those from before a schema change, see `PullDiagnosticsResult::provisional`.
    pub(crate) provisional: bool,
    /// See `PullDiagnosticsResult::database`.
    pub(crate) database: Option<u64>,
}

/// What a step asks the task to do.
pub(crate) enum Effect {
    /// Runs the diagnostics of a document, and sends [`Event::Analysed`] when they are done.
    Analyse(Analyse),
    /// Publishes diagnostics, and sends [`Event::Sent`] when they were written. One is in flight
    /// at a time.
    Send {
        uri: Uri,
        version: Option<i32>,
        diagnostics: Vec<lsp::Diagnostic>,
    },
    /// Checks whether the database of `uri` is reachable, and sends [`Event::Probed`] with `probe`,
    /// which no other probe in flight has. One is in flight at a time for each database.
    Probe { probe: usize, uri: Uri },
    /// Asks the client to request inlay hints and semantic tokens again.
    RefreshEditorFeatures,
}

/// A change of a document of the workspace, which a step makes through the `write` it gets.
pub(crate) enum Write {
    Open {
        uri: Uri,
        version: i32,
        text: String,
    },
    Change {
        uri: Uri,
        version: i32,
        text: String,
    },
    Close {
        uri: Uri,
    },
}

impl Write {
    pub(crate) fn uri(&self) -> &Uri {
        match self {
            Write::Open { uri, .. } | Write::Change { uri, .. } | Write::Close { uri } => uri,
        }
    }

    /// Writes the workspace, and returns the generation of the text it has now, see
    /// [`Document::generation`].
    pub(crate) fn apply(
        self,
        workspace: &dyn Workspace,
        project_key: ProjectKey,
    ) -> Result<Option<u64>, WorkspaceError> {
        let path = PgLSPath::new(document_path(self.uri()));
        match self {
            Write::Open { version, text, .. } => workspace
                .open_file(OpenFileParams {
                    project_key,
                    path,
                    version,
                    content: text,
                })
                .map(|opened| opened.generation),
            Write::Change { version, text, .. } => workspace
                .change_file(ChangeFileParams {
                    project_key,
                    path,
                    version,
                    content: text,
                })
                .map(|changed| changed.generation),
            Write::Close { .. } => workspace
                .close_file(CloseFileParams { project_key, path })
                .map(|()| None),
        }
    }
}

/// A diagnostics run of [`Effect::Analyse`].
#[derive(Clone)]
pub(crate) struct Analyse {
    pub(crate) slot: u32,
    pub(crate) run: u64,
    pub(crate) uri: Uri,
    /// Whether the catalog of the database may not be loaded, as the last run of the document
    /// didn't have it or there was none. The run doesn't wait for it, so the task loads it next to
    /// the run rather than with the probe after it.
    pub(crate) load_ahead: bool,
}

impl Analyse {
    /// Analyses the document as `workspace` has it now. Its text is that of the run's start
    /// unless a step changed the document since, with a new generation, and then the step drops
    /// the result. The run doesn't wait for a catalog that is still loading.
    pub(crate) fn execute(&self, workspace: &dyn Workspace, project_key: ProjectKey) -> Found {
        let params = PullFileDiagnosticsParams {
            project_key,
            path: PgLSPath::new(document_path(&self.uri)),
            max_diagnostics: u32::MAX,
            categories: RuleCategoriesBuilder::default().all().build(),
            only: Vec::new(),
            skip: Vec::new(),
        };
        let pulled = catalog_wait::without_waiting(|| workspace.pull_file_diagnostics(params));
        let result = match pulled {
            Ok(result) => result,
            Err(err) => {
                error!(
                    "Failed to pull the diagnostics of {}: {err}",
                    self.uri.as_str()
                );
                return Found::default();
            }
        };
        // Stopped by a change of the document or of its settings. A stopped pull has no
        // diagnostics, which doesn't mean that the document has none: the step that stopped it
        // starts another run, or the refresh after the settings reload does.
        Found {
            diagnostics: (!result.stopped).then_some(result.diagnostics),
            without_database: result.without_database,
            provisional: result.provisional,
            database: result.database,
        }
    }
}

/// Tells the diagnostics of two runs apart without keeping them: a hash of what the client gets.
fn fingerprint(diagnostics: &[lsp::Diagnostic]) -> Option<u64> {
    let mut hasher = FxHasher::default();
    hasher.write(&serde_json::to_vec(diagnostics).ok()?);
    Some(hasher.finish())
}

impl SessionState {
    /// A state whose diagnostics have positions in `encoding`.
    pub(crate) fn new(debounce: DebounceDurations, encoding: PositionEncoding) -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            by_uri: FxHashMap::default(),
            next_run: 0,
            outbox: VecDeque::new(),
            sending: false,
            probes: Vec::new(),
            waiting: VecDeque::new(),
            debounce,
            encoding,
        }
    }

    /// Handles `event` at `now`, the time since the session started, makes its changes of the
    /// workspace's documents with `write`, which returns the generation of the text the
    /// workspace has after it, and appends what the task has to do to `effects`, in order. O(1),
    /// except for building the line index of a text, the writes, converting the diagnostics of a
    /// run, and [`Event::Refresh`], [`Event::Timer`] and a probe that finds the database, which
    /// are O(documents).
    pub(crate) fn step(
        &mut self,
        now: Duration,
        event: Event,
        mut write: impl FnMut(Write) -> Option<u64>,
        effects: &mut Vec<Effect>,
    ) {
        match event {
            Event::DidOpen { uri, version, text } => {
                let line_index = Arc::new(LineIndex::new(&text));
                let generation = write(Write::Open {
                    uri: uri.clone(),
                    version,
                    text,
                });
                let doc = Document {
                    generation,
                    version,
                    line_index,
                };
                let slot = self.slot_of(&uri, &doc);
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                s.open = true;
                s.doc = doc;
                s.wanted = None;
                // A clear that an earlier close left waiting stays: the run below replaces it,
                // or, if the run fails, it clears the diagnostics of the closed document.
                self.start(slot, now, effects);
            }
            Event::DidChange { uri, version, text } => {
                let Some(slot) = self.open_slot(&uri) else {
                    debug!("ignoring a change of {}, which isn't open", uri.as_str());
                    return;
                };
                let line_index = Arc::new(LineIndex::new(&text));
                let generation = write(Write::Change {
                    uri: uri.clone(),
                    version,
                    text,
                });
                let doc = Document {
                    generation,
                    version,
                    line_index,
                };
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                let at = now + Self::debounce_of(self.debounce, s.analysis);
                s.doc = doc;
                // The run of the old text stays current until the debounce fires, and its
                // diagnostics are dropped.
                s.wanted = Some(at);
            }
            Event::DidSave { uri } => {
                let flagged = self
                    .open_slot(&uri)
                    .and_then(|slot| self.slots.get_mut(slot as usize))
                    .filter(|s| s.lacks_database());
                if let Some(s) = flagged {
                    s.retries = 0;
                    self.probe(uri, effects);
                }
            }
            Event::DidClose { uri } => {
                let Some(slot) = self.open_slot(&uri) else {
                    debug!("ignoring a close of {}, which isn't open", uri.as_str());
                    return;
                };
                let database = self.database_of(&uri);
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    s.open = false;
                    s.wanted = None;
                    s.retry = None;
                    s.retries = 0;
                    s.forget_database();
                    s.shown = None;
                }
                if let Some(index) = self.waiting.iter().position(|waiting| *waiting == uri) {
                    self.waiting.remove(index);
                    // It was to ask for all documents of its database.
                    let mut others = self.slots.iter();
                    let next = others.find(|s| {
                        s.open
                            && s.lacks_database()
                            && s.database.is_some()
                            && s.database == database
                    });
                    if let Some(next) = next.map(|s| s.uri.clone()) {
                        self.probe(next, effects);
                    }
                }
                write(Write::Close { uri });
                self.publish(slot, (None, Vec::new()), effects);
            }
            Event::Timer => {
                let mut refused_by = FxHashSet::default();
                for slot in 0..self.slots.len() {
                    let retried = self.slots.get_mut(slot).and_then(|s| {
                        s.retry.take_if(|at| *at <= now)?;
                        if let Some(address) = &s.refused_by
                            && !refused_by.insert(address.clone())
                        {
                            s.retry = Some(now + REFUSED_PROBE_WAIT);
                            return None;
                        }
                        s.retries += 1;
                        s.lacks_database().then(|| s.uri.clone())
                    });
                    if let Some(uri) = retried {
                        self.probe(uri, effects);
                    }
                }
                for slot in 0..self.slots.len() {
                    let due = self
                        .slots
                        .get_mut(slot)
                        .and_then(|s| s.wanted.take_if(|at| *at <= now));
                    if due.is_some() {
                        self.start(slot as u32, now, effects);
                    }
                }
            }
            Event::Refresh => {
                // A run that still finds the database unreachable is probed after it publishes.
                for s in &mut self.slots {
                    s.retry = None;
                    s.forget_database();
                }
                for probe in &mut self.probes {
                    probe.database = None;
                }
                self.refresh(now, effects);
            }
            Event::Analysed {
                slot,
                run,
                found:
                    Found {
                        diagnostics,
                        without_database,
                        provisional,
                        database,
                    },
            } => {
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                // A newer run started, e.g. after a refresh, and has newer settings.
                let Some(current) = s.run.filter(|current| current.id == run) else {
                    debug!("dropping the diagnostics of run {run}, which a newer run replaced");
                    return;
                };
                s.run = None;
                // A run that a change stopped or that failed says nothing about how long the
                // document takes. One whose text changed while it ran does: it analysed a whole
                // text of the document.
                if diagnostics.is_some() {
                    s.analysis = Some(now.saturating_sub(current.started));
                }
                // The document was closed or changed since the run started, possibly closed and
                // opened again with the same version.
                if !s.open || current.generation != s.doc.generation {
                    debug!(
                        "dropping the diagnostics of run {run}: {} changed since",
                        s.uri.as_str()
                    );
                    self.release(slot);
                    return;
                }
                let Some(diagnostics) = diagnostics else {
                    return;
                };
                let uri = s.uri.clone();
                let diagnostics: Vec<lsp::Diagnostic> = diagnostics
                    .into_iter()
                    .filter_map(|diagnostic| {
                        utils::diagnostic_to_lsp(
                            diagnostic,
                            &uri,
                            &s.doc.line_index,
                            self.encoding,
                            None,
                        )
                        .inspect_err(|err| error!("failed to convert diagnostic to LSP: {err:?}"))
                        .ok()
                    })
                    .collect();
                let version = Some(s.doc.version);
                let found = fingerprint(&diagnostics).map(|found| (version, found));
                if provisional && found.is_some() && s.shown == found {
                    debug!("run {run} of {} found nothing new", uri.as_str());
                } else {
                    s.shown = found;
                    self.publish(slot, (version, diagnostics), effects);
                }
                // A run lacks what needs the catalog of a database it can't reach, and only an
                // edit or a refresh would run it again. The probe after it refreshes once it
                // finds the database, also if the backoff that kept the run from it has ended
                // when the probe runs.
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    // Diagnostics with the catalog from before a schema change are replaced too.
                    s.checked_without_database |= without_database || provisional;
                    s.provisional = provisional;
                    s.found_database = !(without_database || provisional);
                    s.database = database;
                    s.retries = 0;
                }
                self.probe(uri, effects);
            }
            Event::Sent => {
                self.sending = false;
                self.kick(effects);
            }
            Event::Probed {
                probe,
                reachable,
                retry_after,
            } => self.probed(now, probe, reachable, retry_after, None, effects),
            Event::Refused {
                probe,
                address,
                retry_after,
            } => {
                for s in &mut self.slots {
                    if s.retry.is_some() && s.refused_by.as_ref() == Some(&address) {
                        s.retry = Some(now + retry_after);
                    }
                }
                self.probed(now, probe, false, Some(retry_after), Some(address), effects);
            }
            Event::AnsweredWithoutDatabase { uri } => {
                // The database may be back already, which a probe before this didn't know.
                if let Some(s) = self
                    .open_slot(&uri)
                    .and_then(|slot| self.slots.get_mut(slot as usize))
                {
                    s.checked_without_database = true;
                    s.retries = 0;
                }
                self.probe(uri, effects);
            }
            Event::AnsweredWhileLoading { uri } => {
                if let Some(s) = self
                    .open_slot(&uri)
                    .and_then(|slot| self.slots.get_mut(slot as usize))
                {
                    s.answered_while_loading = true;
                    s.retries = 0;
                }
                self.probe(uri, effects);
            }
        }
    }

    /// `probe` found its database reachable or not, see [`Event::Probed`] and, if `refused_by` an
    /// address, [`Event::Refused`]. The answer is for every
    /// document that waits for this database, also if the one that asked was closed or got another
    /// database since. O(documents), so that many open documents are checked again after one probe.
    fn probed(
        &mut self,
        now: Duration,
        probe: usize,
        reachable: bool,
        retry_after: Option<Duration>,
        refused_by: Option<String>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(index) = self.probes.iter().position(|p| p.id == probe) else {
            return;
        };
        let probe = self.probes.remove(index);
        if reachable && probe.database.is_some() {
            // The answer is for them too.
            let mut waiting = std::mem::take(&mut self.waiting);
            waiting.retain(|uri| self.database_of(uri) != probe.database);
            self.waiting = waiting;
        }
        self.start_probes(effects);
        let mut refresh = false;
        let mut others = Vec::new();
        let mut other_databases = FxHashSet::default();
        for slot in 0..self.slots.len() {
            let Some(s) = self.slots.get_mut(slot).filter(|s| s.open) else {
                continue;
            };
            let lacks_database = s.lacks_database();
            if !probe.answers(s) || !(lacks_database || s.uri == probe.uri) {
                // Another database may be back too, which one of its documents finds out for all.
                // As any other probe, it starts the count of the probes after a backoff again: one
                // during the backoff of a database that is back would leave a document past its
                // probes stale.
                if reachable
                    && lacks_database
                    && s.database.is_none_or(|other| other_databases.insert(other))
                {
                    s.retries = 0;
                    others.push(s.uri.clone());
                }
                continue;
            }
            s.retry = None;
            let check = if reachable {
                s.retries = 0;
                s.provisional = false;
                let answered = std::mem::take(&mut s.answered_while_loading);
                let checked = std::mem::take(&mut s.checked_without_database);
                refresh |= checked || answered;
                checked
            } else {
                // A probe during the backoff of a database that is back finds it unreachable
                // too, and nothing else may come until the backoff ends.
                s.checked_without_database = true;
                if refused_by.is_some() {
                    s.retries = 0;
                }
                s.refused_by.clone_from(&refused_by);
                if s.retries < PROBE_RETRIES_MAX {
                    s.retry = retry_after.map(|retry| now + retry);
                } else {
                    debug!(
                        "not probing the database of {} again after {PROBE_RETRIES_MAX} probes in a row",
                        s.uri.as_str()
                    );
                }
                // The run finds the failure that the workspace remembers, and doesn't wait
                // for the catalog any more.
                std::mem::take(&mut s.provisional)
            };
            if check {
                self.start(slot as u32, now, effects);
            }
        }
        if refresh {
            effects.push(Effect::RefreshEditorFeatures);
        }
        for uri in others {
            self.probe(uri, effects);
        }
    }

    /// When the next debounced run or the next probe after a backoff is due, see
    /// [`Event::Timer`]. O(documents).
    pub(crate) fn next_deadline(&self) -> Option<Duration> {
        self.slots
            .iter()
            .flat_map(|s| s.wanted.into_iter().chain(s.retry))
            .min()
    }

    /// The current state of the document `uri`, if it is open.
    pub(crate) fn snapshot(&self, uri: &Uri) -> Option<Document> {
        let slot = self.open_slot(uri)?;
        self.slots.get(slot as usize).map(|s| s.doc.clone())
    }

    /// Whether a document whose workspace file is at `path` is open. O(documents).
    pub(crate) fn has_open(&self, path: &Path) -> bool {
        self.slots
            .iter()
            .any(|s| s.open && document_path(&s.uri) == path)
    }

    fn open_slot(&self, uri: &Uri) -> Option<u32> {
        let slot = *self.by_uri.get(uri)?;
        self.slots
            .get(slot as usize)
            .is_some_and(|s| s.open)
            .then_some(slot)
    }

    /// The [`Slot::database`] of the document `uri`, if it is open.
    fn database_of(&self, uri: &Uri) -> Option<u64> {
        self.slots.get(self.open_slot(uri)? as usize)?.database
    }

    /// The slot of `uri`, which is new or reused if the document has none.
    fn slot_of(&mut self, uri: &Uri, doc: &Document) -> u32 {
        if let Some(&slot) = self.by_uri.get(uri) {
            return slot;
        }
        let empty = Slot {
            uri: uri.clone(),
            open: false,
            database: None,
            doc: doc.clone(),
            run: None,
            wanted: None,
            pending: None,
            shown: None,
            retry: None,
            refused_by: None,
            retries: 0,
            checked_without_database: false,
            answered_while_loading: false,
            provisional: false,
            found_database: false,
            analysis: None,
        };
        let slot = match self.free.pop() {
            Some(slot) => {
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    *s = empty;
                }
                slot
            }
            None => {
                self.slots.push(empty);
                u32::try_from(self.slots.len() - 1).unwrap_or(u32::MAX)
            }
        };
        self.by_uri.insert(uri.clone(), slot);
        slot
    }

    /// Checks whether the database of `uri` is reachable, after the probe of it in flight if there
    /// is one.
    fn probe(&mut self, uri: Uri, effects: &mut Vec<Effect>) {
        let database = self.database_of(&uri);
        let is_waiting = self.waiting.iter().any(|waiting| {
            *waiting == uri || database.is_some() && self.database_of(waiting) == database
        });
        if !is_waiting {
            self.waiting.push_back(uri);
        }
        self.start_probes(effects);
        if self.waiting.len() > PROBES_WAITING_MAX
            && let Some(dropped) = self.waiting.pop_front()
        {
            debug!(
                "not probing the database of {}: {PROBES_WAITING_MAX} probes wait",
                dropped.as_str()
            );
        }
    }

    /// Starts the waiting probes whose database has none in flight, oldest first.
    /// O([`PROBES_WAITING_MAX`] × [`PROBES_IN_FLIGHT_MAX`]).
    fn start_probes(&mut self, effects: &mut Vec<Effect>) {
        let mut next = 0;
        while let Some(uri) = self.waiting.get(next) {
            let database = self.database_of(uri);
            if self.probes.iter().any(|p| p.database == database) {
                next += 1;
                continue;
            }
            if self.probes.len() >= PROBES_IN_FLIGHT_MAX {
                debug!(
                    "the probe of {} waits: {PROBES_IN_FLIGHT_MAX} are in flight",
                    uri.as_str()
                );
                return;
            }
            let Some(uri) = self.waiting.remove(next) else {
                return;
            };
            // The lowest free number, so that the states of the exploration stay few.
            let id = (0..PROBES_IN_FLIGHT_MAX)
                .find(|id| self.probes.iter().all(|p| p.id != *id))
                .unwrap_or(PROBES_IN_FLIGHT_MAX);
            effects.push(Effect::Probe {
                probe: id,
                uri: uri.clone(),
            });
            self.probes.push(Probe { id, uri, database });
        }
    }

    /// Whether the answer of `probe` is for the document `uri`.
    #[cfg(feature = "testing")]
    pub(crate) fn is_answer_of(&self, probe: usize, uri: &Uri) -> bool {
        let slot = self.open_slot(uri).and_then(|s| self.slots.get(s as usize));
        let probe = self.probes.iter().find(|p| p.id == probe);
        slot.zip(probe).is_some_and(|(s, p)| p.answers(s))
    }

    /// Runs every open document again, and asks the client to request inlay hints and semantic
    /// tokens again, which may have changed too.
    fn refresh(&mut self, now: Duration, effects: &mut Vec<Effect>) {
        for slot in 0..self.slots.len() {
            if self.slots.get(slot).is_some_and(|s| s.open) {
                self.start(slot as u32, now, effects);
            }
        }
        effects.push(Effect::RefreshEditorFeatures);
    }

    /// How long a change of a document waits before its run starts, when its last run took
    /// `analysis`: [`DIAGNOSTICS_DEBOUNCE_FACTOR`] times that, within the bounds of `debounce`,
    /// and the longest until a run finished. A small document is checked almost at once after a
    /// keystroke; a large one, whose run would mostly analyse text that the next keystroke
    /// replaces, still waits for the burst to end. O(1).
    pub(crate) fn debounce_of(debounce: DebounceDurations, analysis: Option<Duration>) -> Duration {
        let max = debounce.diagnostics_max;
        let min = debounce.diagnostics_min.min(max);
        analysis.map_or(max, |analysis| {
            analysis
                .saturating_mul(DIAGNOSTICS_DEBOUNCE_FACTOR)
                .clamp(min, max)
        })
    }

    /// Starts a run of the document in `slot` at `now`, which replaces its current run.
    fn start(&mut self, slot: u32, now: Duration, effects: &mut Vec<Effect>) {
        let Some(s) = self.slots.get_mut(slot as usize) else {
            return;
        };
        let id = self.next_run;
        self.next_run += 1;
        s.run = Some(Run {
            id,
            generation: s.doc.generation,
            started: now,
        });
        effects.push(Effect::Analyse(Analyse {
            slot,
            run: id,
            uri: s.uri.clone(),
            load_ahead: !s.found_database,
        }));
    }

    /// Makes `publish` the next one of the document in `slot`, in place of the one waiting.
    fn publish(
        &mut self,
        slot: u32,
        publish: (Option<i32>, Vec<lsp::Diagnostic>),
        effects: &mut Vec<Effect>,
    ) {
        let Some(s) = self.slots.get_mut(slot as usize) else {
            return;
        };
        if s.pending.replace(publish).is_none() {
            self.outbox.push_back(slot);
        }
        self.kick(effects);
    }

    /// Sends the oldest waiting publish, unless one is in flight.
    fn kick(&mut self, effects: &mut Vec<Effect>) {
        while !self.sending {
            let Some(slot) = self.outbox.pop_front() else {
                return;
            };
            let Some(s) = self.slots.get_mut(slot as usize) else {
                continue;
            };
            let Some((version, diagnostics)) = s.pending.take() else {
                continue;
            };
            effects.push(Effect::Send {
                uri: s.uri.clone(),
                version,
                diagnostics,
            });
            self.sending = true;
            self.release(slot);
        }
    }

    /// Frees `slot` if nothing refers to its document any more.
    fn release(&mut self, slot: u32) {
        let Some(s) = self.slots.get(slot as usize) else {
            return;
        };
        if s.open || s.pending.is_some() || s.run.is_some() {
            return;
        }
        self.by_uri.remove(&s.uri);
        self.free.push(slot);
    }
}

/// What tells two states apart, for the exhaustive exploration of the simulation tests.
#[cfg(feature = "testing")]
impl SessionState {
    /// Appends the run ids and generations that the documents refer to.
    pub(crate) fn ids(&self, runs: &mut Vec<u64>, generations: &mut Vec<u64>) {
        for (index, s) in self.slots.iter().enumerate() {
            if !self.free.contains(&(index as u32)) {
                generations.extend(s.doc.generation);
                runs.extend(s.run.map(|run| run.id));
                generations.extend(s.run.and_then(|run| run.generation));
            }
        }
    }

    /// Hashes the state with each run id and generation replaced by its rank in `runs` and
    /// `generations`, the sorted ids of the whole exploration's state: the state only compares
    /// them for equality, so states that differ only in their numbering behave alike. The
    /// generation stands for the line index, the ranges and messages for the diagnostics, and the
    /// time left until `now` for a deadline.
    pub(crate) fn fingerprint(
        &self,
        state: &mut impl std::hash::Hasher,
        now: Duration,
        runs: &[u64],
        generations: &[u64],
    ) {
        use std::hash::Hash;
        let rank = |ids: &[u64], id: u64| ids.binary_search(&id).ok();
        (self.sending, &self.free, &self.outbox).hash(state);
        (&self.probes, &self.waiting).hash(state);
        for (index, s) in self.slots.iter().enumerate() {
            if self.free.contains(&(index as u32)) {
                continue;
            }
            (
                &s.uri,
                s.open,
                s.doc.generation.map(|g| rank(generations, g)),
                s.doc.version,
            )
                .hash(state);
            s.run
                .map(|run| {
                    let generation = run.generation.map(|g| rank(generations, g));
                    let running = now.saturating_sub(run.started);
                    (rank(runs, run.id), generation, running)
                })
                .hash(state);
            s.analysis.hash(state);
            s.wanted.map(|at| at.saturating_sub(now)).hash(state);
            let retry = s.retry.map(|at| at.saturating_sub(now));
            (retry, &s.refused_by, s.retries, s.provisional, s.shown).hash(state);
            s.database.hash(state);
            // `found_database` only decides whether the task loads the catalog early.
            (s.checked_without_database, s.answered_while_loading).hash(state);
            if let Some((version, diagnostics)) = &s.pending {
                version.hash(state);
                for diagnostic in diagnostics {
                    (diagnostic.range, &diagnostic.message).hash(state);
                }
            }
            s.pending.is_some().hash(state);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The races that the server had, each as the order of events that caused it.

    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn uri() -> Uri {
        Uri::from_str("file:///workspace/document.sql").unwrap()
    }

    fn state() -> SessionState {
        SessionState::new(DebounceDurations::default(), PositionEncoding::Utf8)
    }

    /// The generation that the workspace gives the text of `write`: a new one for each.
    fn generation_of(write: &Write) -> Option<u64> {
        static GENERATIONS: AtomicU64 = AtomicU64::new(0);
        match write {
            Write::Open { .. } | Write::Change { .. } => {
                Some(GENERATIONS.fetch_add(1, Ordering::Relaxed))
            }
            Write::Close { .. } => None,
        }
    }

    fn step(state: &mut SessionState, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        state.step(Duration::ZERO, event, |w| generation_of(&w), &mut effects);
        effects
    }

    /// The writes of the step of `event`.
    fn writes(state: &mut SessionState, event: Event) -> Vec<Write> {
        let mut writes = Vec::new();
        let write = |write: Write| {
            let generation = generation_of(&write);
            writes.push(write);
            generation
        };
        state.step(Duration::ZERO, event, write, &mut Vec::new());
        writes
    }

    /// Steps `state` at the time of its next deadline.
    fn timer(state: &mut SessionState) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(now) = state.next_deadline() {
            state.step(now, Event::Timer, |w| generation_of(&w), &mut effects);
        }
        effects
    }

    fn open(state: &mut SessionState, version: i32) -> (u32, u64) {
        run_of(&step(
            state,
            Event::DidOpen {
                uri: uri(),
                version,
                text: "select 1;".into(),
            },
        ))
    }

    fn change(state: &mut SessionState, version: i32) -> Vec<Write> {
        writes(
            state,
            Event::DidChange {
                uri: uri(),
                version,
                text: format!("select {version};"),
            },
        )
    }

    fn close(state: &mut SessionState) -> Vec<Effect> {
        step(state, Event::DidClose { uri: uri() })
    }

    fn analysed(state: &mut SessionState, (slot, run): (u32, u64)) -> Vec<Effect> {
        step(
            state,
            Event::Analysed {
                slot,
                run,
                found: Found {
                    diagnostics: Some(Vec::new()),
                    without_database: false,
                    provisional: false,
                    ..Found::default()
                },
            },
        )
    }

    /// The run that `effects` start.
    fn run_of(effects: &[Effect]) -> (u32, u64) {
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Analyse(analyse) => Some((analyse.slot, analyse.run)),
                _ => None,
            })
            .expect("a run starts")
    }

    /// The versions that `effects` publish, `None` for a clear.
    fn sent(effects: &[Effect]) -> Vec<Option<i32>> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Send { version, .. } => Some(*version),
                _ => None,
            })
            .collect()
    }

    /// Keeps a publish in flight, so that the next ones wait.
    fn busy(state: &mut SessionState) {
        state.sending = true;
    }

    /// The generation of the document's current state, if it is open.
    fn generation(state: &SessionState) -> Option<u64> {
        state.snapshot(&uri()).and_then(|doc| doc.generation)
    }

    /// Steps `state` with `event` at `now`.
    fn step_at(state: &mut SessionState, now: Duration, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        state.step(now, event, |w| generation_of(&w), &mut effects);
        effects
    }

    /// The debounce of a change of a document opened at zero whose first run took `took`.
    fn debounce_after(took: Duration) -> Duration {
        let mut state = state();
        let (slot, run) = open(&mut state, 0);
        let finished = Event::Analysed {
            slot,
            run,
            found: Found {
                diagnostics: Some(Vec::new()),
                without_database: false,
                provisional: false,
                ..Found::default()
            },
        };
        step_at(&mut state, took, finished);
        let changed = Event::DidChange {
            uri: uri(),
            version: 1,
            text: "select 2;".into(),
        };
        let now = took + Duration::from_secs(1);
        step_at(&mut state, now, changed);
        state.next_deadline().expect("the change is debounced") - now
    }

    /// A change of a document waits twice as long as its last run took, within the bounds.
    #[test]
    fn the_debounce_follows_the_last_run() {
        let ms = Duration::from_millis;
        let debounce = DebounceDurations::default();
        assert_eq!(debounce_after(ms(8)), debounce.diagnostics_min);
        assert_eq!(debounce_after(ms(100)), ms(200));
        assert_eq!(debounce_after(ms(450)), debounce.diagnostics_max);
        assert_eq!(
            SessionState::debounce_of(debounce, None),
            debounce.diagnostics_max,
            "a document not analysed yet waits the longest"
        );
        let inverted = DebounceDurations {
            diagnostics_min: ms(500),
            ..debounce
        };
        assert_eq!(
            SessionState::debounce_of(inverted, Some(ms(1))),
            inverted.diagnostics_max,
            "the shortest debounce is capped by the longest"
        );
    }

    /// A run that a change stopped doesn't shorten the debounce: it took less than a whole run.
    #[test]
    fn a_stopped_run_keeps_the_debounce() {
        let mut state = state();
        let first = open(&mut state, 0);
        let finished = Event::Analysed {
            slot: first.0,
            run: first.1,
            found: Found {
                diagnostics: Some(Vec::new()),
                without_database: false,
                provisional: false,
                ..Found::default()
            },
        };
        step_at(&mut state, Duration::from_millis(400), finished);
        let refreshed = run_of(&step_at(&mut state, Duration::from_secs(1), Event::Refresh));
        let stopped = Event::Analysed {
            slot: refreshed.0,
            run: refreshed.1,
            found: Found {
                diagnostics: None,
                without_database: false,
                provisional: false,
                ..Found::default()
            },
        };
        step_at(&mut state, Duration::from_millis(1001), stopped);
        let now = Duration::from_secs(2);
        let changed = Event::DidChange {
            uri: uri(),
            version: 1,
            text: "select 2;".into(),
        };
        step_at(&mut state, now, changed);
        assert_eq!(
            state.next_deadline(),
            Some(now + DebounceDurations::default().diagnostics_max)
        );
    }

    /// Changes within the short debounce of a small document still start one run, of the last
    /// text, and the run of an older text publishes nothing.
    #[test]
    fn a_short_debounce_still_coalesces() {
        let ms = Duration::from_millis;
        let mut state = state();
        let (slot, run) = open(&mut state, 0);
        let finished = Event::Analysed {
            slot,
            run,
            found: Found {
                diagnostics: Some(Vec::new()),
                without_database: false,
                provisional: false,
                ..Found::default()
            },
        };
        assert_eq!(sent(&step_at(&mut state, ms(5), finished)), [Some(0)]);
        step(&mut state, Event::Sent);
        for (version, at) in [(1, ms(100)), (2, ms(130)), (3, ms(160))] {
            let changed = Event::DidChange {
                uri: uri(),
                version,
                text: format!("select {version};"),
            };
            assert!(step_at(&mut state, at, changed).is_empty());
            assert!(step_at(&mut state, at + ms(20), Event::Timer).is_empty());
        }
        assert_eq!(state.next_deadline(), Some(ms(160) + ms(50)));
        let effects = timer(&mut state);
        assert_eq!(
            effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Analyse(_)))
                .count(),
            1
        );
        let last = run_of(&effects);
        assert_eq!(sent(&analysed(&mut state, last)), [Some(3)]);
    }

    /// #1008: the version repeats on a reopen, the generation doesn't.
    #[test]
    fn a_reopened_document_is_not_current() {
        let mut state = state();
        open(&mut state, 1);
        let opened = generation(&state);
        assert!(opened.is_some());
        close(&mut state);
        assert_eq!(generation(&state), None);
        open(&mut state, 1);
        assert_ne!(generation(&state), opened);
    }

    /// #760 and #1008: a run that finishes after the close, or after the document was opened
    /// again with the same version, publishes nothing.
    #[test]
    fn a_run_of_a_closed_document_publishes_nothing() {
        let mut state = state();
        let first = open(&mut state, 1);
        assert_eq!(sent(&close(&mut state)), [None]);
        assert!(sent(&analysed(&mut state, first)).is_empty());

        let reopened = open(&mut state, 1);
        assert!(sent(&analysed(&mut state, first)).is_empty());
        assert!(sent(&step(&mut state, Event::Sent)).is_empty());
        assert_eq!(sent(&analysed(&mut state, reopened)), [Some(1)]);
    }

    /// #1266, fix 1: a run that started before a change publishes nothing, and the change
    /// reaches the workspace in the same step as the session.
    #[test]
    fn a_run_of_an_older_text_publishes_nothing() {
        let mut state = state();
        let first = open(&mut state, 0);
        let changed = change(&mut state, 1);
        assert!(matches!(
            changed.as_slice(),
            [Write::Change { version: 1, .. }]
        ));
        assert!(sent(&analysed(&mut state, first)).is_empty());
        let second = run_of(&timer(&mut state));
        assert_eq!(sent(&analysed(&mut state, second)), [Some(1)]);
    }

    /// #1266, fix 2: diagnostics that wait for an earlier publish are replaced by the clear of a
    /// close, so the clear comes last.
    #[test]
    fn a_close_replaces_the_diagnostics_waiting_before_it() {
        let mut state = state();
        let run = open(&mut state, 0);
        busy(&mut state);
        assert!(sent(&analysed(&mut state, run)).is_empty());
        assert!(sent(&close(&mut state)).is_empty());
        assert_eq!(sent(&step(&mut state, Event::Sent)), [None]);
        assert!(sent(&step(&mut state, Event::Sent)).is_empty());
    }

    /// #1420: a run that finishes after a newer one, e.g. one that started before the linter was
    /// disabled, doesn't replace its diagnostics.
    #[test]
    fn an_older_run_publishes_nothing() {
        let mut state = state();
        let older = open(&mut state, 0);
        let newer = run_of(&step(&mut state, Event::Refresh));
        assert_eq!(sent(&analysed(&mut state, newer)), [Some(0)]);
        step(&mut state, Event::Sent);
        assert!(sent(&analysed(&mut state, older)).is_empty());
    }

    /// #1477: a document opened again while the clear of its close waits keeps the diagnostics of
    /// its run.
    #[test]
    fn a_reopen_keeps_its_diagnostics() {
        let mut state = state();
        open(&mut state, 0);
        busy(&mut state);
        close(&mut state);
        let reopened = open(&mut state, 0);
        analysed(&mut state, reopened);
        assert_eq!(sent(&step(&mut state, Event::Sent)), [Some(0)]);
        assert!(sent(&step(&mut state, Event::Sent)).is_empty());
    }

    /// #1489 and #1487: the step of a close closes the workspace's file and the document at once,
    /// so a request never finds the document open without its file.
    #[test]
    fn a_close_closes_the_file_and_the_document_at_once() {
        let mut state = state();
        open(&mut state, 0);
        let closed = writes(&mut state, Event::DidClose { uri: uri() });
        assert!(matches!(closed.as_slice(), [Write::Close { .. }]));
        assert!(state.snapshot(&uri()).is_none());
    }

    /// #1496: a close overtaken by a reopen and a second close while a publish is in flight
    /// clears once.
    #[test]
    fn a_close_reopen_and_close_clear_once() {
        let mut state = state();
        open(&mut state, 0);
        busy(&mut state);
        close(&mut state);
        let reopened = open(&mut state, 1);
        analysed(&mut state, reopened);
        close(&mut state);
        assert_eq!(sent(&step(&mut state, Event::Sent)), [None]);
        assert!(sent(&step(&mut state, Event::Sent)).is_empty());
    }

    /// A document opened again whose run fails gets the clear of its close, instead of keeping
    /// the diagnostics of the closed one.
    #[test]
    fn a_reopen_whose_run_fails_is_cleared() {
        let mut state = state();
        open(&mut state, 0);
        busy(&mut state);
        close(&mut state);
        let (slot, run) = open(&mut state, 0);
        let failed = Event::Analysed {
            slot,
            run,
            found: Found {
                diagnostics: None,
                without_database: false,
                provisional: false,
                ..Found::default()
            },
        };
        assert!(sent(&step(&mut state, failed)).is_empty());
        assert_eq!(sent(&step(&mut state, Event::Sent)), [None]);
    }

    /// A run of a closed document can read the text of the document opened again with the same
    /// version, which the version doesn't tell apart. Its diagnostics are dropped before anything
    /// converts them with the line index of another text.
    #[test]
    fn a_run_that_read_a_reopened_text_publishes_nothing() {
        use pgls_configuration::PartialConfiguration;
        use pgls_configuration::database::PartialDatabaseConfiguration;
        use pgls_workspace::workspace::server::WorkspaceServer;
        use pgls_workspace::workspace::{RegisterProjectFolderParams, UpdateSettingsParams};

        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        let mut configuration = PartialConfiguration::init();
        configuration.db = Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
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
        let mut state = state();
        // Steps `event` with the workspace, and returns the run it starts.
        let handle = |state: &mut SessionState, event| {
            let mut effects = Vec::new();
            let write = |write: Write| write.apply(&workspace, project_key).unwrap();
            state.step(Duration::ZERO, event, write, &mut effects);
            effects.into_iter().find_map(|effect| match effect {
                Effect::Analyse(analyse) => Some(analyse),
                _ => None,
            })
        };
        let open = |text: &str| Event::DidOpen {
            uri: uri(),
            version: 1,
            text: text.into(),
        };

        let first = handle(&mut state, open("select 1;")).unwrap();
        handle(&mut state, Event::DidClose { uri: uri() });
        handle(&mut state, open("select 1;\n\nselect from;\n")).unwrap();
        let found = first.execute(&workspace, project_key);
        assert!(
            found
                .diagnostics
                .as_ref()
                .is_some_and(|found| !found.is_empty())
        );
        let analysed = Event::Analysed {
            slot: first.slot,
            run: first.run,
            found,
        };
        assert!(step(&mut state, analysed).is_empty());
    }

    /// #1371: a document checked while the database was down is checked again once a probe finds
    /// it back, and a burst of publishes probes at most twice.
    #[test]
    fn a_document_checked_without_the_database_is_checked_again() {
        let probes = |effects: &[Effect]| {
            effects
                .iter()
                .filter(|effect| matches!(effect, Effect::Probe { .. }))
                .count()
        };
        let mut state = state();
        let run = open(&mut state, 0);
        assert_eq!(probes(&analysed(&mut state, run)), 1);
        let refreshed = run_of(&step(&mut state, Event::Refresh));
        assert_eq!(probes(&analysed(&mut state, refreshed)), 0);
        assert_eq!(
            probes(&step(
                &mut state,
                Event::Probed {
                    probe: 0,
                    reachable: false,
                    retry_after: None,
                }
            )),
            1
        );
        let back = step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
    }

    /// A probe during the workspace's backoff of the database finds it unreachable, also if it is
    /// back. The database is probed again when the backoff ends, so that the documents checked
    /// without it are checked again, also if nothing else happens until then.
    #[test]
    fn a_probe_during_a_backoff_probes_again_when_it_ends() {
        let mut state = state();
        let run = open(&mut state, 0);
        analysed(&mut state, run);
        let backoff = Duration::from_secs(5);
        let unreachable = Event::Probed {
            probe: 0,
            reachable: false,
            retry_after: Some(backoff),
        };
        assert!(step(&mut state, unreachable).is_empty());
        assert_eq!(state.next_deadline(), Some(backoff));
        let probes = timer(&mut state);
        assert!(matches!(probes.as_slice(), [Effect::Probe { .. }]));
        let back = step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
        assert_eq!(state.next_deadline(), None);
    }

    /// Seed 172 of the seeded simulation with faults: the probes of documents that publish
    /// while one is in flight wait each, so a document's probe isn't replaced by that of another
    /// document, whose project may have another database or none. And each document keeps its
    /// own probe after a backoff, so two unreachable databases are both probed again.
    #[test]
    fn every_document_keeps_its_probe() {
        let mut state = state();
        let document =
            |name: &str| Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap();
        let probed = |effects: &[Effect]| -> Vec<Uri> {
            effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Probe { uri, .. } => Some(uri.clone()),
                    _ => None,
                })
                .collect()
        };
        let mut runs = Vec::new();
        for name in ["a", "b", "c"] {
            let opened = Event::DidOpen {
                uri: document(name),
                version: 0,
                text: "select 1;".into(),
            };
            runs.push(run_of(&step(&mut state, opened)));
        }
        let mut probes = Vec::new();
        for run in runs {
            probes.extend(probed(&analysed(&mut state, run)));
        }
        assert_eq!(probes, [document("a")]);

        let reachable = Event::Probed {
            probe: 0,
            reachable: true,
            retry_after: None,
        };
        assert_eq!(probed(&step(&mut state, reachable)), [document("b")]);
        // `b`'s and `c`'s databases are both unreachable, with backoffs that end at other times:
        // each document is probed again when its own ends (#1575 kept one retry in total).
        let unreachable = |retry_after| Event::Probed {
            probe: 0,
            reachable: false,
            retry_after: Some(retry_after),
        };
        let (first, second) = (Duration::from_secs(5), Duration::from_secs(10));
        assert_eq!(
            probed(&step(&mut state, unreachable(first))),
            [document("c")]
        );
        assert!(probed(&step(&mut state, unreachable(second))).is_empty());
        assert_eq!(state.next_deadline(), Some(first));
        assert_eq!(probed(&timer(&mut state)), [document("b")]);
        let third = Duration::from_secs(20);
        assert!(probed(&step(&mut state, unreachable(third))).is_empty());
        assert_eq!(probed(&timer(&mut state)), [document("c")]);
    }

    /// The probe after a backoff only runs while it can refresh something: a close of its
    /// document or a refresh drops it, a workspace that doesn't say when it retries schedules
    /// none, and a database that stays down is probed at most [`PROBE_RETRIES_MAX`] times in a
    /// row.
    #[test]
    fn the_probes_after_a_backoff_stop() {
        let backoff = Duration::from_secs(5);
        let unreachable = |retry_after| Event::Probed {
            probe: 0,
            reachable: false,
            retry_after,
        };
        let probed_after_a_run = |state: &mut SessionState| {
            let run = open(state, 0);
            analysed(state, run);
        };

        // An older workspace, or one without a backoff.
        let mut session = state();
        probed_after_a_run(&mut session);
        step(&mut session, unreachable(None));
        assert_eq!(session.next_deadline(), None);

        let mut session = state();
        probed_after_a_run(&mut session);
        step(&mut session, unreachable(Some(backoff)));
        close(&mut session);
        assert_eq!(session.next_deadline(), None);

        let mut session = state();
        probed_after_a_run(&mut session);
        step(&mut session, unreachable(Some(backoff)));
        let refreshed = run_of(&step(&mut session, Event::Refresh));
        analysed(&mut session, refreshed);
        assert_eq!(session.next_deadline(), None);

        let mut session = state();
        probed_after_a_run(&mut session);
        step(&mut session, unreachable(Some(backoff)));
        for _ in 0..PROBE_RETRIES_MAX {
            assert!(matches!(
                timer(&mut session).as_slice(),
                [Effect::Probe { .. }]
            ));
            step(&mut session, unreachable(Some(backoff)));
        }
        assert_eq!(session.next_deadline(), None);
    }

    /// A database that refuses connections, e.g. one that starts after the editor, is probed for as
    /// long as the document is open, and once it's back, the document is checked again at the next
    /// probe. A database that times out afterwards gets its limited probes.
    #[test]
    fn a_database_that_refuses_connections_is_probed_until_it_is_back() {
        let retry_after = Duration::from_secs(2);
        let refused = || Event::Refused {
            probe: 0,
            address: "localhost:5432".to_string(),
            retry_after,
        };
        let down = |state: &mut SessionState| {
            let run = open(state, 0);
            analysed(state, run);
            // An hour.
            for _ in 0..1_800 {
                assert!(step(state, refused()).is_empty());
                let probes = timer(state);
                assert!(matches!(probes.as_slice(), [Effect::Probe { .. }]));
            }
        };
        let probed = |reachable| Event::Probed {
            probe: 0,
            reachable,
            retry_after: (!reachable).then_some(retry_after),
        };

        let mut session = state();
        down(&mut session);
        let back = step(&mut session, probed(true));
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
        assert_eq!(session.next_deadline(), None);

        let mut session = state();
        down(&mut session);
        step(&mut session, refused());
        close(&mut session);
        assert_eq!(session.next_deadline(), None);

        let mut session = state();
        down(&mut session);
        step(&mut session, refused());
        for _ in 0..PROBE_RETRIES_MAX {
            assert_eq!(timer(&mut session).len(), 1);
            step(&mut session, probed(false));
        }
        assert_eq!(session.next_deadline(), None);
    }

    /// The documents of an address that refuses connections are probed by one of them per
    /// interval, another address by its own. If the one that probes is closed, another takes over,
    /// and once the database is back, all of them are checked again.
    #[test]
    fn one_probe_checks_a_refusing_address_for_its_documents() {
        let retry_after = Duration::from_secs(2);
        let document =
            |name: &str| Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap();
        let address = |uri: &Uri| {
            if *uri == document("other") {
                "b:1"
            } else {
                "a:1"
            }
        };
        // Steps `event` at `now` and answers its effects until nothing is left to do, with the database of
        // `a:1` reachable if `back`. Returns the documents that were probed and checked.
        let drive = |state: &mut SessionState, now: Duration, event: Event, back: bool| {
            let (mut events, mut probed, mut checked) = (VecDeque::from([event]), vec![], vec![]);
            while let Some(event) = events.pop_front() {
                let mut effects = Vec::new();
                state.step(now, event, |w| generation_of(&w), &mut effects);
                for effect in effects {
                    events.push_back(match effect {
                        Effect::Analyse(analyse) => {
                            let up = back && address(&analyse.uri) == "a:1";
                            checked.push(analyse.uri.clone());
                            Event::Analysed {
                                slot: analyse.slot,
                                run: analyse.run,
                                found: Found {
                                    diagnostics: Some(Vec::new()),
                                    without_database: !up,
                                    ..Found::default()
                                },
                            }
                        }
                        Effect::Send { .. } => Event::Sent,
                        Effect::Probe { uri, .. } => {
                            let address = address(&uri);
                            probed.push(uri);
                            if back && address == "a:1" {
                                Event::Probed {
                                    probe: 0,
                                    reachable: true,
                                    retry_after: None,
                                }
                            } else {
                                Event::Refused {
                                    probe: 0,
                                    address: address.to_string(),
                                    retry_after,
                                }
                            }
                        }
                        Effect::RefreshEditorFeatures => continue,
                    });
                }
            }
            (probed, checked)
        };
        let timer = |state: &mut SessionState, back: bool| {
            let now = state.next_deadline().expect("the next probe");
            drive(state, now, Event::Timer, back)
        };

        let mut state = state();
        let names = ["first", "second", "third", "other"];
        for name in names {
            let opened = Event::DidOpen {
                uri: document(name),
                version: 0,
                text: "select 1;".into(),
            };
            drive(&mut state, Duration::ZERO, opened, false);
        }
        for _ in 0..10 {
            let (probed, checked) = timer(&mut state, false);
            assert_eq!(probed, [document("first"), document("other")]);
            assert_eq!(checked, []);
        }

        // The probe of `first` is in flight when it's closed, so its answer says nothing.
        let now = state.next_deadline().expect("the next probe");
        step_at(&mut state, now, Event::Timer);
        let closed = Event::DidClose {
            uri: document("first"),
        };
        step_at(&mut state, now, closed);
        drive(
            &mut state,
            now,
            Event::Probed {
                probe: 0,
                reachable: false,
                retry_after: None,
            },
            false,
        );
        let (probed, _) = timer(&mut state, false);
        assert!(probed.contains(&document("second")), "{probed:?}");

        let mut rechecked = Vec::new();
        for _ in 0..2 {
            rechecked.extend(timer(&mut state, true).1);
        }
        assert_eq!(rechecked, [document("second"), document("third")]);
    }

    /// Seeds 19706 and 77553 of the seeded simulation with faults: a run without the database,
    /// during its backoff, whose probe runs after the backoff ended, finds the database
    /// reachable. The run says that it couldn't use the database, so the probe refreshes.
    #[test]
    fn a_run_without_the_database_is_checked_again_when_the_probe_finds_it() {
        let mut state = state();
        let (slot, run) = open(&mut state, 0);
        let analysed = Event::Analysed {
            slot,
            run,
            found: Found {
                diagnostics: Some(Vec::new()),
                without_database: true,
                provisional: false,
                ..Found::default()
            },
        };
        let probes = step(&mut state, analysed);
        assert!(
            probes
                .iter()
                .any(|effect| matches!(effect, Effect::Probe { .. }))
        );
        let back = step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
    }

    /// A request that answered without the database after a probe found it back is probed, so
    /// that its answer is refreshed.
    #[test]
    fn a_request_without_the_database_is_probed() {
        let mut state = state();
        open(&mut state, 0);
        let answered = step(&mut state, Event::AnsweredWithoutDatabase { uri: uri() });
        assert!(matches!(answered.as_slice(), [Effect::Probe { .. }]));
        let back = step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(matches!(back.last(), Some(Effect::RefreshEditorFeatures)));
    }

    /// The first load of a catalog: a run and the requests don't wait for it, and once the probe
    /// after the run finds it, the document is checked once more, with one refresh of the inlay
    /// hints and semantic tokens. The run after that loads nothing ahead.
    #[test]
    fn the_first_load_refreshes_a_document_once() {
        let mut state = state();
        let opened = step(
            &mut state,
            Event::DidOpen {
                uri: uri(),
                version: 1,
                text: "select 1;".into(),
            },
        );
        assert!(loads_ahead(&opened));
        step(&mut state, Event::AnsweredWhileLoading { uri: uri() });
        let loading = found(&mut state, run_of(&opened), true, true);
        assert!(matches!(loading.as_slice(), [Effect::Send { .. }]));

        let probed = |reachable| Event::Probed {
            probe: 0,
            reachable,
            retry_after: None,
        };
        let loaded = step(&mut state, probed(true));
        let [
            Effect::Probe { .. },
            Effect::Analyse(_),
            Effect::RefreshEditorFeatures,
        ] = loaded.as_slice()
        else {
            panic!("the document is checked again, and its other probe is next");
        };
        // The probe that the run asked for finds nothing left to do, nor does the one after the
        // second run.
        assert!(step(&mut state, probed(true)).is_empty());
        step(&mut state, Event::Sent);
        found(&mut state, run_of(&loaded), false, false);
        assert!(step(&mut state, probed(true)).is_empty());
        let refreshed = step(
            &mut state,
            Event::DidChange {
                uri: uri(),
                version: 2,
                text: "select 2;".into(),
            },
        );
        assert!(refreshed.is_empty());
        assert!(!loads_ahead(&timer(&mut state)));
    }

    /// Provisional diagnostics leave out what depends on the catalog. If the database can't be
    /// reached, the document is checked again, once, to add it: the second run finds the failure
    /// instead of a catalog that is loading.
    #[test]
    fn provisional_diagnostics_are_completed_when_the_database_is_down() {
        let mut state = state();
        let opened = open(&mut state, 0);
        found(&mut state, opened, true, true);
        let down = || Event::Probed {
            probe: 0,
            reachable: false,
            retry_after: Some(Duration::from_secs(5)),
        };
        let completed = step(&mut state, down());
        assert!(matches!(completed.as_slice(), [Effect::Analyse(_)]));
        found(&mut state, run_of(&completed), true, false);
        assert!(step(&mut state, down()).is_empty());
    }

    /// The runs of a document that is opened while the configuration loads find the same without the
    /// catalog, as does one after a schema change with the old catalog: the client gets it once. A
    /// complete run, another text and a reopened document are always published.
    #[test]
    fn a_provisional_run_that_finds_nothing_new_publishes_nothing() {
        let mut state = state();
        let sends = |effects: &[Effect]| {
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Send { .. }))
        };
        let opened = open(&mut state, 0);
        assert!(sends(&found(&mut state, opened, true, true)));
        step(&mut state, Event::Sent);

        let again = run_of(&step(&mut state, Event::Refresh));
        assert!(!sends(&found(&mut state, again, true, true)));
        let complete = run_of(&step(&mut state, Event::Refresh));
        assert!(sends(&found(&mut state, complete, false, false)));
        step(&mut state, Event::Sent);
        let outdated = run_of(&step(&mut state, Event::Refresh));
        assert!(!sends(&found(&mut state, outdated, false, true)));

        change(&mut state, 1);
        let changed = run_of(&timer(&mut state));
        assert!(sends(&found(&mut state, changed, true, true)));
        step(&mut state, Event::Sent);
        close(&mut state);
        step(&mut state, Event::Sent);
        let reopened = open(&mut state, 1);
        assert!(sends(&found(&mut state, reopened, true, true)));
    }

    /// Requests of inlay hints that raced the load of the catalog refresh those, but don't check a
    /// document again whose diagnostics have the catalog.
    #[test]
    fn a_late_request_during_a_load_checks_nothing_again() {
        let mut state = state();
        let opened = open(&mut state, 0);
        found(&mut state, opened, false, false);
        step(&mut state, Event::AnsweredWhileLoading { uri: uri() });
        let probed = || Event::Probed {
            probe: 0,
            reachable: true,
            retry_after: None,
        };
        let refreshed = step(&mut state, probed());
        assert!(matches!(
            refreshed.as_slice(),
            [Effect::Probe { .. }, Effect::RefreshEditorFeatures]
        ));
    }

    /// Whether the run that `effects` start loads the catalog next to it.
    fn loads_ahead(effects: &[Effect]) -> bool {
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Analyse(analyse) if analyse.load_ahead))
    }

    /// The run `run` of `slot` finished without its database or with `provisional` diagnostics.
    fn found(
        state: &mut SessionState,
        (slot, run): (u32, u64),
        without_database: bool,
        provisional: bool,
    ) -> Vec<Effect> {
        let found = Found {
            diagnostics: Some(Vec::new()),
            without_database,
            provisional,
            ..Found::default()
        };
        step(state, Event::Analysed { slot, run, found })
    }

    /// The document `name` of the tests with several databases.
    fn document(name: &str) -> Uri {
        Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap()
    }

    /// The probes that `effects` start.
    fn probes_of(effects: &[Effect]) -> Vec<(usize, Uri)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Probe { probe, uri } => Some((*probe, uri.clone())),
                _ => None,
            })
            .collect()
    }

    fn open_document(state: &mut SessionState, name: &str) -> (u32, u64) {
        let opened = Event::DidOpen {
            uri: document(name),
            version: 0,
            text: "select 1;".into(),
        };
        run_of(&step(state, opened))
    }

    /// The run finished while the catalog of its database `database` was loading.
    fn analysed_while_loading(
        state: &mut SessionState,
        (slot, run): (u32, u64),
        database: u64,
    ) -> Vec<Effect> {
        let found = Found {
            diagnostics: Some(Vec::new()),
            without_database: true,
            provisional: true,
            database: Some(database),
        };
        step(state, Event::Analysed { slot, run, found })
    }

    /// The answer of `probe`.
    fn answer(state: &mut SessionState, probe: usize, reachable: bool) -> Vec<Effect> {
        let probed = Event::Probed {
            probe,
            reachable,
            retry_after: (!reachable).then_some(Duration::from_secs(5)),
        };
        step(state, probed)
    }

    /// A database that doesn't answer holds back only its own documents: another one is probed
    /// meanwhile, and its documents are checked again. The documents of one database are probed one
    /// after the other.
    #[test]
    fn a_database_that_does_not_answer_holds_back_no_other() {
        const HANGS: u64 = 1;
        const ANSWERS: u64 = 2;
        let mut state = state();
        let a = open_document(&mut state, "a");
        assert_eq!(
            probes_of(&analysed_while_loading(&mut state, a, HANGS)),
            [(0, document("a"))]
        );
        let a2 = open_document(&mut state, "a2");
        assert_eq!(
            probes_of(&analysed_while_loading(&mut state, a2, HANGS)),
            []
        );
        let b = open_document(&mut state, "b");
        assert_eq!(
            probes_of(&analysed_while_loading(&mut state, b, ANSWERS)),
            [(1, document("b"))]
        );
        let found = answer(&mut state, 1, true);
        assert_eq!(run_of(&found).0, b.0);

        // The probe of `a` ends: `a` is checked again without its database, and `a2` is next.
        let failed = answer(&mut state, 0, false);
        assert_eq!(run_of(&failed).0, a.0);
        assert_eq!(probes_of(&failed), [(0, document("a2"))]);
    }

    /// The settings give a document another database while the probe of its old one doesn't answer:
    /// the new one is probed at once, and the late answer changes nothing.
    #[test]
    fn a_document_that_gets_another_database_does_not_wait_for_the_old_one() {
        let mut state = state();
        let run = open_document(&mut state, "a");
        assert_eq!(
            probes_of(&analysed_while_loading(&mut state, run, 1)).len(),
            1
        );

        let refreshed = run_of(&step(&mut state, Event::Refresh));
        assert_eq!(
            probes_of(&analysed_while_loading(&mut state, refreshed, 2)),
            [(1, document("a"))]
        );
        assert!(answer(&mut state, 0, false).is_empty());
        assert_eq!(state.next_deadline(), None);
        assert!(matches!(
            answer(&mut state, 1, true).as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
    }

    /// Many documents wait for their databases: what one probe finds out is for all documents of its
    /// database, so the probes grow with the databases, not with the documents. All are checked
    /// again, once if the database is there, and also if it isn't, to complete their diagnostics.
    #[test]
    fn one_probe_answers_for_every_document_of_its_database() {
        const DOCUMENTS: usize = 600;
        const DATABASES: usize = 10;
        for reachable in [true, false] {
            let mut state = state();
            let runs: Vec<_> = (0..DOCUMENTS)
                .map(|index| open_document(&mut state, &index.to_string()))
                .collect();
            let mut effects = VecDeque::new();
            for (index, run) in runs.into_iter().enumerate() {
                let database = (index % DATABASES) as u64;
                effects.extend(analysed_while_loading(&mut state, run, database));
            }
            let (mut probes, mut checked) = (0, vec![0; DOCUMENTS]);
            while let Some(effect) = effects.pop_front() {
                let event = match effect {
                    Effect::Analyse(analyse) => {
                        let index = analyse.slot as usize;
                        checked[index] += 1;
                        Event::Analysed {
                            slot: analyse.slot,
                            run: analyse.run,
                            found: Found {
                                diagnostics: Some(Vec::new()),
                                without_database: !reachable,
                                database: Some((index % DATABASES) as u64),
                                ..Found::default()
                            },
                        }
                    }
                    Effect::Send { .. } => Event::Sent,
                    Effect::Probe { probe, .. } => {
                        probes += 1;
                        Event::Probed {
                            probe,
                            reachable,
                            retry_after: (!reachable).then_some(Duration::from_secs(5)),
                        }
                    }
                    Effect::RefreshEditorFeatures => continue,
                };
                effects.extend(step(&mut state, event));
            }
            assert_eq!(checked, vec![1; DOCUMENTS], "reachable: {reachable}");
            assert!(probes <= 6 * DATABASES, "{probes} probes");
            // The probes after the backoff are as few.
            assert_eq!(state.next_deadline().is_some(), !reachable);
            let retried = probes_of(&timer(&mut state)).len();
            assert_eq!(retried, if reachable { 0 } else { DATABASES });
            assert!(state.waiting.len() <= DATABASES);
        }
    }

    /// The document that was to ask for all documents of its database is closed, while its probe
    /// waits or is in flight: the others are checked again all the same.
    #[test]
    fn a_closed_document_leaves_its_probe_to_the_others() {
        let close = |state: &mut SessionState, name: &str| {
            let uri = document(name);
            step(state, Event::DidClose { uri })
        };
        let mut state = state();
        for name in ["a", "b", "c", "d"] {
            let run = open_document(&mut state, name);
            analysed_while_loading(&mut state, run, 1);
        }
        assert_eq!(state.waiting, [document("b")]);
        close(&mut state, "b");
        assert_eq!(state.waiting.len(), 1);
        close(&mut state, "a");
        assert_eq!(state.waiting, [document("c")]);
        let found = answer(&mut state, 0, true);
        let checked = |effect: &&Effect| matches!(effect, Effect::Analyse(_));
        assert_eq!(found.iter().filter(checked).count(), 2);
        assert_eq!(probes_of(&found), []);
        assert!(state.waiting.is_empty());
    }

    /// At most [`PROBES_IN_FLIGHT_MAX`] databases are probed at a time. The next one follows once
    /// one of them answered.
    #[test]
    fn the_probes_in_flight_are_limited() {
        let mut state = state();
        for database in 0..PROBES_IN_FLIGHT_MAX + 2 {
            let run = open_document(&mut state, &database.to_string());
            let probes = probes_of(&analysed_while_loading(&mut state, run, database as u64));
            assert_eq!(probes.len(), usize::from(database < PROBES_IN_FLIGHT_MAX));
        }
        let next = document(&PROBES_IN_FLIGHT_MAX.to_string());
        assert_eq!(probes_of(&answer(&mut state, 3, false)), [(3, next)]);
    }

    /// #1692: with two databases, one down, the probe of a document whose database is up
    /// refreshed every document, because the other's run marked the session. The refresh ran
    /// that document without its database again, and the next probe refreshed again, for as long
    /// as the database stayed down. A probe refreshes only its own document, and only if
    /// something of it was checked without the database.
    #[test]
    fn a_database_that_stays_down_refreshes_nothing_else() {
        let document =
            |name: &str| Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap();
        let (up, down) = (document("up"), document("down"));
        let mut state = state();
        let mut effects = VecDeque::new();
        for uri in [&up, &down] {
            let opened = Event::DidOpen {
                uri: uri.clone(),
                version: 0,
                text: "select 1;".into(),
            };
            effects.extend(step(&mut state, opened));
        }
        // Does the effects as a workspace whose database of `down` stays down would, until
        // nothing is left to do or the bound is reached.
        let (mut runs, mut steps) = (0, 0);
        while let Some(effect) = effects.pop_front() {
            steps += 1;
            assert!(steps <= 1_000, "the session never settles");
            let event = match effect {
                Effect::Analyse(analyse) => {
                    runs += 1;
                    Event::Analysed {
                        slot: analyse.slot,
                        run: analyse.run,
                        found: Found {
                            diagnostics: Some(Vec::new()),
                            without_database: analyse.uri == down,
                            provisional: false,
                            ..Found::default()
                        },
                    }
                }
                Effect::Send { .. } => Event::Sent,
                Effect::Probe { uri, .. } => Event::Probed {
                    probe: 0,
                    reachable: uri == up,
                    retry_after: None,
                },
                Effect::RefreshEditorFeatures => continue,
            };
            effects.extend(step(&mut state, event));
        }
        assert_eq!(
            runs, 2,
            "a document was checked again while its database is down"
        );

        // `down`'s database comes back. A request of `up` answers without its database, and its
        // probe finds it: `up` is checked again, and `down`, which ran without its database, is
        // probed, finds it and is checked again too.
        let probed = |effects: &[Effect]| -> Vec<Uri> {
            effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Probe { uri, .. } => Some(uri.clone()),
                    _ => None,
                })
                .collect()
        };
        let answered = Event::AnsweredWithoutDatabase { uri: up.clone() };
        assert_eq!(
            probed(&step(&mut state, answered)),
            std::slice::from_ref(&up)
        );
        let reachable = Event::Probed {
            probe: 0,
            reachable: true,
            retry_after: None,
        };
        let back = step(&mut state, reachable);
        assert_eq!(run_of(&back).0, state.by_uri[&up]);
        assert_eq!(probed(&back), std::slice::from_ref(&down));
        let reachable = Event::Probed {
            probe: 0,
            reachable: true,
            retry_after: None,
        };
        assert_eq!(run_of(&step(&mut state, reachable)).0, state.by_uri[&down]);
    }

    /// Round 91 of the `lsp_steps` fuzz target: a database stays down past the probes after its
    /// backoffs. The probe after a run of a document of another database probes the document
    /// (#1692) during the backoff, which didn't start its count again, so it got no probe after
    /// the backoff. Nothing probed it again, and it kept its diagnostics without the database
    /// after the database came back.
    #[test]
    fn a_document_past_its_probes_is_probed_again_after_another_probe() {
        let document =
            |name: &str| Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap();
        let (up, down) = (document("up"), document("down"));
        let backoff = Duration::from_secs(5);
        // Steps `event` at `now` and does the effects as a workspace would whose database of
        // `down` is reachable if `back`, until nothing is left to do. Returns the runs of `down`.
        let drive = |state: &mut SessionState, now: Duration, event: Event, back: bool| {
            let (mut events, mut runs) = (VecDeque::from([event]), 0);
            for _ in 0..1_000 {
                let Some(event) = events.pop_front() else {
                    return runs;
                };
                let mut effects = Vec::new();
                state.step(now, event, |w| generation_of(&w), &mut effects);
                for effect in effects {
                    events.push_back(match effect {
                        Effect::Analyse(analyse) => {
                            runs += usize::from(analyse.uri == down);
                            Event::Analysed {
                                slot: analyse.slot,
                                run: analyse.run,
                                found: Found {
                                    diagnostics: Some(Vec::new()),
                                    without_database: analyse.uri == down && !back,
                                    provisional: false,
                                    ..Found::default()
                                },
                            }
                        }
                        Effect::Send { .. } => Event::Sent,
                        Effect::Probe { uri, .. } => {
                            let reachable = uri == up || back;
                            Event::Probed {
                                probe: 0,
                                reachable,
                                retry_after: (!reachable).then_some(backoff),
                            }
                        }
                        Effect::RefreshEditorFeatures => continue,
                    });
                }
            }
            panic!("the session never settles");
        };
        // Fires the timers until none is left. Returns the runs of `down`.
        let timers = |state: &mut SessionState, now: &mut Duration, back: bool| {
            let mut runs = 0;
            for _ in 0..2 * PROBE_RETRIES_MAX {
                let Some(at) = state.next_deadline() else {
                    return runs;
                };
                *now = at;
                runs += drive(state, at, Event::Timer, back);
            }
            panic!("the timers never stop");
        };

        let mut state = state();
        let mut now = Duration::ZERO;
        for uri in [&up, &down] {
            let opened = Event::DidOpen {
                uri: uri.clone(),
                version: 0,
                text: "select 1;".into(),
            };
            drive(&mut state, now, opened, false);
        }
        // `down`'s database stays down past every probe after a backoff.
        timers(&mut state, &mut now, false);
        // `up` changes. The probe after its run finds its database, and probes `down`, whose
        // database is still down.
        let changed = Event::DidChange {
            uri: up.clone(),
            version: 1,
            text: "select 2;".into(),
        };
        drive(&mut state, now, changed, false);
        now = state.next_deadline().expect("the change is debounced");
        drive(&mut state, now, Event::Timer, false);
        // `down`'s database is back: `down` is checked again after the backoff.
        assert_eq!(
            timers(&mut state, &mut now, true),
            1,
            "a document checked without its database isn't checked again"
        );
    }

    /// Two documents of a database that is down: `stale` was checked without it, and its probe
    /// found it down, without a time to probe again. The other is open, and nothing is in flight.
    fn stale_document() -> (SessionState, Uri, Uri) {
        let document =
            |name: &str| Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap();
        let (stale, other) = (document("stale"), document("other"));
        let mut state = state();
        for uri in [&stale, &other] {
            let opened = Event::DidOpen {
                uri: uri.clone(),
                version: 0,
                text: "select 1;".into(),
            };
            let run = run_of(&step(&mut state, opened));
            found(&mut state, run, uri == &stale, false);
            step(&mut state, Event::Sent);
            let probed = Event::Probed {
                probe: 0,
                reachable: uri != &stale,
                retry_after: None,
            };
            step(&mut state, probed);
        }
        // The probe of `other` found its database, and asked for one of `stale`.
        let down = Event::Probed {
            probe: 0,
            reachable: false,
            retry_after: None,
        };
        assert!(step(&mut state, down).is_empty());
        (state, stale, other)
    }

    /// Asserts that a probe that finds the database probes `stale`, and that `stale` is checked
    /// again once that finds it too.
    fn assert_checked_again(state: &mut SessionState, stale: &Uri) {
        let back = || Event::Probed {
            probe: 0,
            reachable: true,
            retry_after: None,
        };
        let probed = step(state, back());
        assert!(
            matches!(probed.as_slice(), [Effect::Probe { uri, .. }] if uri == stale),
            "a document checked without its database isn't probed"
        );
        let checked = step(state, back());
        assert!(matches!(
            checked.as_slice(),
            [Effect::Analyse(analyse), Effect::RefreshEditorFeatures] if analyse.uri == *stale
        ));
    }

    /// Seeds 2776 and 11858 of the random sessions: a document was closed while the probe of its
    /// database was in flight. The probe found the database, but was ignored with its document, so
    /// the other documents checked without the database kept their diagnostics.
    #[test]
    fn a_probe_whose_document_closed_probes_the_others() {
        let (mut state, stale, other) = stale_document();
        let answered = Event::AnsweredWithoutDatabase { uri: other.clone() };
        assert!(matches!(
            step(&mut state, answered).as_slice(),
            [Effect::Probe { .. }]
        ));
        step(&mut state, Event::DidClose { uri: other });
        assert_checked_again(&mut state, &stale);
    }

    /// Seeds 5159 and 10941 of the random sessions: like
    /// [`a_probe_whose_document_closed_probes_the_others`], but the document was closed before the
    /// answer of its request asked for the probe.
    #[test]
    fn a_probe_for_a_request_of_a_closed_document_probes_the_others() {
        let (mut state, stale, other) = stale_document();
        step(&mut state, Event::DidClose { uri: other.clone() });
        let answered = Event::AnsweredWithoutDatabase { uri: other };
        assert!(matches!(
            step(&mut state, answered).as_slice(),
            [Effect::Probe { .. }]
        ));
        assert_checked_again(&mut state, &stale);
    }

    /// Round 93 of the `lsp_steps` fuzz target: a document's database stays down past its probes
    /// after a backoff, and comes back while nothing else of the document happens. A save of the
    /// document didn't probe it since #1699 dropped `didSave`, so the document kept its
    /// diagnostics without the database. A save of a document that wasn't checked without its
    /// database probes nothing.
    #[test]
    fn a_save_probes_a_document_past_its_probes() {
        let backoff = Duration::from_secs(5);
        let unreachable = || Event::Probed {
            probe: 0,
            reachable: false,
            retry_after: Some(backoff),
        };
        let saved = |state: &mut SessionState| step(state, Event::DidSave { uri: uri() });

        let mut state = state();
        let (slot, run) = open(&mut state, 0);
        analysed(&mut state, (slot, run));
        step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(saved(&mut state).is_empty());

        let run = run_of(&step(&mut state, Event::Refresh));
        let without = Event::Analysed {
            slot,
            run: run.1,
            found: Found {
                diagnostics: Some(Vec::new()),
                without_database: true,
                provisional: false,
                ..Found::default()
            },
        };
        step(&mut state, without);
        step(&mut state, unreachable());
        for _ in 0..PROBE_RETRIES_MAX {
            timer(&mut state);
            step(&mut state, unreachable());
        }
        assert_eq!(
            state.next_deadline(),
            None,
            "the probes after a backoff stop"
        );
        // The database is back.
        assert!(
            matches!(saved(&mut state).as_slice(), [Effect::Probe { .. }]),
            "a save of a document checked without its database doesn't probe it"
        );
        let back = step(
            &mut state,
            Event::Probed {
                probe: 0,
                reachable: true,
                retry_after: None,
            },
        );
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
    }

    /// A closed document's slot is reused once its clear is sent.
    #[test]
    fn closed_documents_free_their_slots() {
        let mut state = state();
        for version in 0..4 {
            let run = open(&mut state, version);
            analysed(&mut state, run);
            step(&mut state, Event::Sent);
            close(&mut state);
            step(&mut state, Event::Sent);
        }
        assert_eq!(state.slots.len(), 1);
        assert!(state.by_uri.is_empty());
    }
}
