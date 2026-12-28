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
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pgls_analyse::RuleCategoriesBuilder;
use pgls_fs::PgLSPath;
use pgls_line_index::{LineIndex, PositionEncoding};
use pgls_workspace::Workspace;
use pgls_workspace::WorkspaceError;
use pgls_workspace::features::diagnostics::PullFileDiagnosticsParams;
use pgls_workspace::workspace::maintenance::{DatabaseId, SchemaState, SchemaVersion};
use pgls_workspace::workspace::{ChangeFileParams, CloseFileParams, OpenFileParams, ProjectKey};
use rustc_hash::FxHashMap;
use tower_lsp_server::ls_types::{self as lsp, Uri};
use tracing::{debug, error};

use crate::documents::Document;
use crate::session::{DebounceDurations, document_path};
use crate::utils;

/// How many times as long as its last run a change of a document waits before its run starts,
/// within [`DebounceDurations::diagnostics_min`] and [`DebounceDurations::diagnostics_max`], see
/// [`SessionState::debounce_of`]. While someone types steadily, at most about a third of the
/// time goes to runs of text that the next keystroke replaces.
const DIAGNOSTICS_DEBOUNCE_FACTOR: u32 = 2;

/// How long the changes of a document wait for a run while more changes come, counted from the first
/// one after the last run started. The next change after that gets its run without a debounce:
/// otherwise the diagnostics would freeze while someone types faster than the debounce, which can
/// be longer than the pause between two keys. A run that the next change stops isn't repeated for
/// as long again, so a document whose analysis takes longer than such a pause costs at most one
/// stopped run in this time.
const DIAGNOSTICS_WAIT_MAX: Duration = Duration::from_secs(1);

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
    /// The versions of the schemas of the databases of the open documents, as the workspace told
    /// last, see [`Event::Schemas`]. Few, so a list.
    schemas: Vec<SchemaVersion>,
    debounce: DebounceDurations,
    encoding: PositionEncoding,
}

#[derive(Clone)]
struct Slot {
    uri: Uri,
    open: bool,
    /// The current state of the document, or the last one if it is closed.
    doc: Document,
    /// The current run of the document. A run that another replaced publishes nothing.
    run: Option<Run>,
    /// When the debounced run that an edit asked for starts, see [`Event::Timer`].
    wanted: Option<Duration>,
    /// When the first change after the last run started came, see [`DIAGNOSTICS_WAIT_MAX`].
    changed: Option<Duration>,
    /// The version and diagnostics the client gets next for the document, no version and none
    /// for the clear of a close. It is in the outbox exactly when it is `Some`.
    pending: Option<(Option<i32>, Vec<lsp::Diagnostic>)>,
    /// The version of the schema that the last finished run of the document worked with, if its
    /// settings use a database. With another version in [`SessionState::schemas`], the diagnostics
    /// are outdated and the document runs again (#1371). The documents of other databases don't
    /// (#1692).
    schema: Option<SchemaVersion>,
    /// How long the last finished run of the document took, from its start until its result
    /// came back, see [`SessionState::debounce_of`]. `None` until a run finished.
    analysis: Option<Duration>,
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
    /// A `didSave`: the database of the document is tried again if it was missing, also once the
    /// workspace's retries ended, and the workspace looks whether its schema changed.
    DidSave {
        uri: Uri,
    },
    DidClose {
        uri: Uri,
    },
    /// The time of [`SessionState::next_deadline`] came: the debounced runs that are due start.
    Timer,
    /// The diagnostics of every document may have changed, because the settings were loaded. A
    /// change of a schema comes as [`Event::Schemas`].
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
    /// The versions of the schemas of the databases of [`SessionState::databases`] now. The
    /// workspace decides when a schema has a new version: it may have changed, or it is available
    /// after a request had to do without it.
    Schemas(Vec<SchemaState>),
}

/// What a run found.
#[derive(Clone, Default)]
pub(crate) struct Found {
    /// The diagnostics, or none if the run failed or a change stopped it.
    pub(crate) diagnostics: Option<Vec<pgls_diagnostics::serde::Diagnostic>>,
    /// The version of the schema when the run began, see [`Slot::schema`].
    pub(crate) schema: Option<SchemaVersion>,
    /// Whether the diagnostics are only those that need no schema.
    pub(crate) early: bool,
    /// How much of its time the run waited for the schema.
    pub(crate) waited: Duration,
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
    /// Lets the workspace try the database again, or look whether its schema changed.
    Recheck(DatabaseId),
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
    /// Whether the run may return only the diagnostics that need no schema if that isn't loaded: until
    /// the first complete ones. Later runs wait, or the client would see findings disappear and come
    /// back whenever the schema changes.
    pub(crate) early: bool,
}

impl Analyse {
    /// Analyses the document as `workspace` has it now. Its text is that of the run's start
    /// unless a step changed the document since, with a new generation, and then the step drops
    /// the result.
    pub(crate) fn execute(&self, workspace: &dyn Workspace, project_key: ProjectKey) -> Found {
        let params = PullFileDiagnosticsParams {
            project_key,
            path: PgLSPath::new(document_path(&self.uri)),
            max_diagnostics: u32::MAX,
            categories: RuleCategoriesBuilder::default().all().build(),
            only: Vec::new(),
            skip: Vec::new(),
        };
        let pulled = if self.early {
            workspace.pull_early_file_diagnostics(params)
        } else {
            workspace.pull_file_diagnostics(params)
        };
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
            schema: result.schema,
            early: result.early,
            waited: result.waited,
        }
    }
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
            schemas: Vec::new(),
            debounce,
            encoding,
        }
    }

    /// Handles `event` at `now`, the time since the session started, makes its changes of the
    /// workspace's documents with `write`, which returns the generation of the text the
    /// workspace has after it, and appends what the task has to do to `effects`, in order. O(1),
    /// except for building the line index of a text, the writes, converting the diagnostics of a
    /// run, and [`Event::Refresh`], [`Event::Timer`] and [`Event::Schemas`], which are
    /// O(documents).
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
                    diagnostics_shown: 0,
                    is_complete: false,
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
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                let doc = Document {
                    generation,
                    version,
                    line_index,
                    diagnostics_shown: s.doc.diagnostics_shown,
                    is_complete: s.doc.is_complete,
                };
                let changed = *s.changed.get_or_insert(now);
                let at = if now.saturating_sub(changed) >= DIAGNOSTICS_WAIT_MAX {
                    now
                } else {
                    now + Self::debounce_of(self.debounce, s.analysis)
                };
                s.doc = doc;
                // The run of the old text stays current until the debounce fires, and its
                // diagnostics are dropped.
                s.wanted = Some(at);
                effects.extend(s.schema.map(|schema| Effect::Recheck(schema.database)));
            }
            Event::DidSave { uri } => {
                let schema = self
                    .open_slot(&uri)
                    .and_then(|slot| self.slots.get(slot as usize))
                    .and_then(|s| s.schema);
                if let Some(schema) = schema {
                    effects.push(Effect::Recheck(schema.database));
                }
            }
            Event::DidClose { uri } => {
                let Some(slot) = self.open_slot(&uri) else {
                    debug!("ignoring a close of {}, which isn't open", uri.as_str());
                    return;
                };
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    s.open = false;
                    s.wanted = None;
                    s.schema = None;
                }
                write(Write::Close { uri });
                self.publish(slot, (None, Vec::new()), effects);
            }
            Event::Timer => {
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
            Event::Refresh => self.refresh(now, effects),
            Event::Analysed {
                slot,
                run,
                found:
                    Found {
                        diagnostics,
                        schema,
                        early,
                        waited,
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
                    // The wait for the schema isn't work that a run of the next text repeats.
                    let took = now.saturating_sub(current.started);
                    s.analysis = Some(took.saturating_sub(waited));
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
                let diagnostics = diagnostics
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
                self.publish(slot, (version, diagnostics), effects);
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    // The document was opened or got another database, whose schema may be loaded for
                    // long already.
                    let known = s.schema.map(|schema| schema.database);
                    let database = schema.map(|schema| schema.database);
                    effects.extend(database.filter(|_| database != known).map(Effect::Recheck));
                    s.schema = schema;
                    s.doc.is_complete |= !early;
                }
                // The schema may have changed during the run.
                self.start_outdated(slot, now, effects);
            }
            Event::Sent => {
                self.sending = false;
                self.kick(effects);
            }
            Event::Schemas(schemas) => {
                // Hints and tokens don't tell their version. They can be from any that the workspace
                // told before, or from one before the workspace told of the database.
                // Without the schema they are as empty as before.
                let mut available = schemas.iter().filter(|state| !state.is_failed);
                let is_changed = available.any(|state| {
                    let told = |known: &&SchemaVersion| known.database == state.schema.database;
                    self.schemas
                        .iter()
                        .find(told)
                        .map_or(!state.is_first, |known| *known != state.schema)
                });
                self.schemas = schemas.into_iter().map(|state| state.schema).collect();
                for slot in 0..self.slots.len() {
                    self.start_outdated(slot as u32, now, effects);
                }
                if is_changed {
                    effects.push(Effect::RefreshEditorFeatures);
                }
            }
        }
    }

    /// Whether `schemas` has a later version than `known` of its database. A run can know a later one
    /// than the workspace told so far.
    fn is_outdated(known: SchemaVersion, schemas: &[SchemaVersion]) -> bool {
        schemas
            .iter()
            .any(|schema| schema.database == known.database && schema.version > known.version)
    }

    /// Runs the document in `slot` again if the schema has another version than the one its last run
    /// worked with, unless a run is in flight, which is compared when it finishes, or will start.
    fn start_outdated(&mut self, slot: u32, now: Duration, effects: &mut Vec<Effect>) {
        let is_outdated = self.slots.get(slot as usize).is_some_and(|s| {
            let is_idle = s.open && s.run.is_none() && s.wanted.is_none();
            is_idle
                && s.schema
                    .is_some_and(|schema| Self::is_outdated(schema, &self.schemas))
        });
        if is_outdated {
            self.start(slot, now, effects);
        }
    }

    /// The databases of the open documents, sorted, each once. O(documents).
    pub(crate) fn databases(&self) -> Vec<DatabaseId> {
        let schemas = self.slots.iter().filter_map(|s| s.schema);
        let mut databases: Vec<_> = schemas.map(|schema| schema.database).collect();
        databases.sort_unstable();
        databases.dedup();
        databases
    }

    /// When the next debounced run is due, see [`Event::Timer`]. O(documents).
    pub(crate) fn next_deadline(&self) -> Option<Duration> {
        self.slots.iter().filter_map(|s| s.wanted).min()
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

    /// The slot of `uri`, which is new or reused if the document has none.
    fn slot_of(&mut self, uri: &Uri, doc: &Document) -> u32 {
        if let Some(&slot) = self.by_uri.get(uri) {
            return slot;
        }
        let empty = Slot {
            uri: uri.clone(),
            open: false,
            doc: doc.clone(),
            run: None,
            wanted: None,
            changed: None,
            pending: None,
            schema: None,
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
        s.changed = None;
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
            early: !s.doc.is_complete,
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
        s.doc.diagnostics_shown = publish.1.len();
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
        self.schemas.hash(state);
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
            // Longer than the limit is as good as the limit.
            s.changed
                .map(|at| now.saturating_sub(at).min(DIAGNOSTICS_WAIT_MAX))
                .hash(state);
            (s.schema, s.doc.is_complete).hash(state);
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
                    ..Found::default()
                },
            },
        )
    }

    /// An edit doesn't change what the client shows until the next publish, a close clears it.
    #[test]
    fn a_document_knows_how_many_diagnostics_the_client_shows() {
        use pgls_diagnostics::DiagnosticExt;

        let shown = |state: &SessionState| state.snapshot(&uri()).map(|doc| doc.diagnostics_shown);
        let mut state = state();
        let (slot, run) = open(&mut state, 1);
        assert_eq!(shown(&state), Some(0));
        let diagnostic = pgls_diagnostics::serde::Diagnostic::new(
            pgls_diagnostics::Error::from(WorkspaceError::runtime("a diagnostic"))
                .with_file_span(pgls_text_size::TextRange::empty(0.into())),
        );
        step(
            &mut state,
            Event::Analysed {
                slot,
                run,
                found: Found {
                    diagnostics: Some(vec![diagnostic; 3]),
                    ..Found::default()
                },
            },
        );
        assert_eq!(shown(&state), Some(3));
        change(&mut state, 2);
        assert_eq!(shown(&state), Some(3));
        let run = run_of(&timer(&mut state));
        analysed(&mut state, run);
        assert_eq!(shown(&state), Some(0));
        close(&mut state);
        open(&mut state, 1);
        assert_eq!(shown(&state), Some(0));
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

    /// Someone types a character every `pause` for `typing`, from `start` on. Each run takes
    /// `analysis`, and is stopped if the next character comes before. Returns when diagnostics were
    /// found, since `start`.
    fn type_steadily(
        state: &mut SessionState,
        start: Duration,
        typing: Duration,
        pause: Duration,
        analysis: Duration,
    ) -> Vec<Duration> {
        let (mut updates, mut version) = (Vec::new(), 1);
        let mut key = start;
        while key < start + typing {
            version += 1;
            let text = "select 1;".repeat(version as usize);
            let (uri, next) = (uri(), key + pause);
            step_at(state, key, Event::DidChange { uri, version, text });
            if let Some(at) = state.next_deadline().filter(|at| *at < next) {
                let (slot, run) = run_of(&step_at(state, at, Event::Timer));
                let stopped = at + analysis >= next;
                let found = Found {
                    diagnostics: (!stopped).then(Vec::new),
                    ..Found::default()
                };
                let done = if stopped { next } else { at + analysis };
                step_at(state, done, Event::Analysed { slot, run, found });
                if !stopped {
                    updates.push(done - start);
                }
            }
            key = next;
        }
        updates
    }

    /// The longest time without an update while someone types for `typing`.
    fn longest_freeze(updates: &[Duration], typing: Duration) -> Duration {
        let starts = [Duration::ZERO].into_iter().chain(updates.iter().copied());
        let ends = updates.iter().copied().chain([typing]);
        starts
            .zip(ends)
            .map(|(from, to)| to.saturating_sub(from))
            .max()
            .unwrap()
    }

    /// After a statement that changed the schema, the run of the refresh waits for the new catalog.
    /// The wait counted as the duration of the analysis, so that every key waited the longest
    /// debounce, and the diagnostics froze until the typing stopped.
    #[test]
    fn a_wait_for_the_schema_does_not_lengthen_the_debounce() {
        let ms = Duration::from_millis;
        let mut state = state();
        let (slot, run) = open(&mut state, 0);
        let found = |waited| Found {
            diagnostics: Some(Vec::new()),
            waited,
            ..Found::default()
        };
        let opened = Event::Analysed {
            slot,
            run,
            found: found(Duration::ZERO),
        };
        step_at(&mut state, ms(8), opened);

        let (slot, run) = run_of(&step_at(&mut state, ms(1_000), Event::Refresh));
        let reloaded = Event::Analysed {
            slot,
            run,
            found: found(ms(892)),
        };
        step_at(&mut state, ms(1_900), reloaded);
        let typing = ms(4_000);
        let updates = type_steadily(&mut state, ms(2_000), typing, ms(60), ms(8));
        assert!(longest_freeze(&updates, typing) <= ms(70), "{updates:?}");
    }

    /// The longest debounce is longer than the pause between two keys. After an analysis that took
    /// long, e.g. the first one with a new catalog, the diagnostics still update while someone types,
    /// and at every key once an analysis was fast.
    #[test]
    fn steady_typing_does_not_freeze_the_diagnostics() {
        let ms = Duration::from_millis;
        for pause in [60, 90, 150].map(ms) {
            let mut state = state();
            let (slot, run) = open(&mut state, 0);
            let slow = Event::Analysed {
                slot,
                run,
                found: Found {
                    diagnostics: Some(Vec::new()),
                    ..Found::default()
                },
            };
            step_at(&mut state, ms(400), slow);
            let typing = ms(4_000);
            let updates = type_steadily(&mut state, ms(1_000), typing, pause, ms(8));
            let freeze = longest_freeze(&updates, typing);
            assert!(
                freeze <= DIAGNOSTICS_WAIT_MAX + pause + ms(8),
                "{updates:?}"
            );
            assert!(updates.len() > 15, "{updates:?}");
        }
    }

    /// In a document whose analysis takes longer than the pause between two keys, every run while
    /// someone types is stopped by the next key. So there is at most one for each
    /// [`DIAGNOSTICS_WAIT_MAX`], and not one for each key once that passed.
    #[test]
    fn runs_do_not_pile_up_while_typing_in_a_large_document() {
        let ms = Duration::from_millis;
        let mut state = state();
        let first_run = open(&mut state, 0).1;
        let analysed = Event::Analysed {
            slot: 0,
            run: first_run,
            found: Found {
                diagnostics: Some(Vec::new()),
                ..Found::default()
            },
        };
        step_at(&mut state, ms(400), analysed);
        let typing = 10 * DIAGNOSTICS_WAIT_MAX;
        let updates = type_steadily(&mut state, ms(1_000), typing, ms(60), ms(400));
        assert!(updates.is_empty());
        let runs = state.next_run - first_run - 1;
        assert!((5..=10).contains(&runs), "{runs}");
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

    const DATABASE: DatabaseId = DatabaseId(1);

    fn schema(database: DatabaseId, version: u64) -> SchemaVersion {
        SchemaVersion { database, version }
    }

    /// The workspace tells that `schemas` are the versions now. The first one of each is 1.
    fn told(state: &mut SessionState, schemas: &[SchemaVersion]) -> Vec<Effect> {
        let states = schemas.iter().map(|&schema| SchemaState {
            schema,
            is_first: schema.version == 1,
            is_failed: false,
        });
        step(state, Event::Schemas(states.collect()))
    }

    /// Finishes `(slot, run)`, which worked with `schema`.
    fn analysed_with(
        state: &mut SessionState,
        (slot, run): (u32, u64),
        schema: SchemaVersion,
    ) -> Vec<Effect> {
        let analysed = Event::Analysed {
            slot,
            run,
            found: Found {
                diagnostics: Some(Vec::new()),
                schema: Some(schema),
                ..Found::default()
            },
        };
        step(state, analysed)
    }

    /// #1371: a document checked while the database was down has the version from before it came
    /// back, and is checked again once the schema has another one. Only once.
    #[test]
    fn a_new_version_of_the_schema_checks_its_documents_again() {
        let mut state = state();
        let run = open(&mut state, 0);
        assert_eq!(state.databases(), []);
        analysed_with(&mut state, run, schema(DATABASE, 1));
        assert_eq!(state.databases(), [DATABASE]);
        assert!(told(&mut state, &[schema(DATABASE, 1)]).is_empty());

        let back = told(&mut state, &[schema(DATABASE, 2)]);
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
        analysed_with(&mut state, run_of(&back), schema(DATABASE, 2));
        assert!(told(&mut state, &[schema(DATABASE, 2)]).is_empty());

        close(&mut state);
        assert_eq!(state.databases(), []);
    }

    /// The first run of a document that uses a database finishes after the database came back: what
    /// the workspace tells first is another version already.
    #[test]
    fn a_version_from_before_the_first_message_is_noticed() {
        let mut state = state();
        let run = open(&mut state, 0);
        analysed_with(&mut state, run, schema(DATABASE, 1));
        let back = told(&mut state, &[schema(DATABASE, 2)]);
        assert!(matches!(
            back.as_slice(),
            [Effect::Analyse(_), Effect::RefreshEditorFeatures]
        ));
    }

    /// Hints that were requested before the first run finished missed the schema, which was there when
    /// the run began: the document is up to date, but not they.
    #[test]
    fn hints_from_before_the_first_message_are_requested_again() {
        let mut state = state();
        let run = open(&mut state, 0);
        analysed_with(&mut state, run, schema(DATABASE, 2));
        let first = told(&mut state, &[schema(DATABASE, 2)]);
        assert!(matches!(first.as_slice(), [Effect::RefreshEditorFeatures]));
    }

    /// A schema that changes during a run doesn't start another one next to it: the run is followed
    /// by one when it finishes with the old version.
    #[test]
    fn a_schema_that_changes_during_a_run_checks_the_document_after_it() {
        let mut state = state();
        let run = open(&mut state, 0);
        analysed_with(&mut state, run, schema(DATABASE, 1));
        told(&mut state, &[schema(DATABASE, 1)]);
        let run = run_of(&step(&mut state, Event::Refresh));
        let changed = told(&mut state, &[schema(DATABASE, 2)]);
        assert!(matches!(
            changed.as_slice(),
            [Effect::RefreshEditorFeatures]
        ));
        let finished = analysed_with(&mut state, run, schema(DATABASE, 1));
        let run = run_of(&finished);
        assert!(
            !analysed_with(&mut state, run, schema(DATABASE, 2))
                .iter()
                .any(|effect| matches!(effect, Effect::Analyse(_)))
        );
    }

    /// The runs of a document may have early diagnostics until one had complete ones, also after a
    /// change. After that they wait for the schema, until the document is opened again.
    #[test]
    fn runs_are_early_until_one_was_complete() {
        let early_of = |effects: &[Effect]| {
            effects.iter().find_map(|effect| match effect {
                Effect::Analyse(analyse) => Some(analyse.early),
                _ => None,
            })
        };
        let mut state = state();
        for version in [1, 4] {
            let (slot, run) = open(&mut state, 0);
            let analysed = Event::Analysed {
                slot,
                run,
                found: Found {
                    diagnostics: Some(Vec::new()),
                    schema: Some(schema(DATABASE, version)),
                    early: true,
                    ..Found::default()
                },
            };
            step(&mut state, analysed);
            let loaded = told(&mut state, &[schema(DATABASE, version + 1)]);
            assert_eq!(early_of(&loaded), Some(true));
            analysed_with(&mut state, run_of(&loaded), schema(DATABASE, version + 1));

            let changed = told(&mut state, &[schema(DATABASE, version + 2)]);
            assert_eq!(early_of(&changed), Some(false));
            analysed_with(&mut state, run_of(&changed), schema(DATABASE, version + 2));
            close(&mut state);
        }
    }

    /// A first load that fails adds what the early diagnostics left out, but hints and tokens have
    /// nothing new.
    #[test]
    fn a_failed_load_only_checks_the_documents_again() {
        let mut state = state();
        let run = open(&mut state, 0);
        analysed_with(&mut state, run, schema(DATABASE, 1));
        let failed = SchemaState {
            schema: schema(DATABASE, 2),
            is_first: false,
            is_failed: true,
        };
        let effects = step(&mut state, Event::Schemas(vec![failed]));
        assert!(matches!(effects.as_slice(), [Effect::Analyse(_)]));
    }

    /// #1692: a database that comes back, or changes, checks only its own documents again.
    #[test]
    fn a_new_version_leaves_the_documents_of_other_databases() {
        let mut state = state();
        let other = DatabaseId(2);
        let mut runs = Vec::new();
        for name in ["a", "b"] {
            let opened = Event::DidOpen {
                uri: Uri::from_str(&format!("file:///workspace/{name}.sql")).unwrap(),
                version: 0,
                text: "select 1;".into(),
            };
            runs.push(run_of(&step(&mut state, opened)));
        }
        analysed_with(&mut state, runs[0], schema(DATABASE, 1));
        analysed_with(&mut state, runs[1], schema(other, 1));
        assert_eq!(state.databases(), [DATABASE, other]);
        let changed = told(&mut state, &[schema(DATABASE, 1), schema(other, 2)]);
        assert_eq!(run_of(&changed).0, runs[1].0);
        let count = changed
            .iter()
            .filter(|effect| matches!(effect, Effect::Analyse(_)))
            .count();
        assert_eq!(count, 1);
    }

    /// The workspace is asked for a look whether the schema changed when a file is opened, edited or saved,
    /// or gets another database, whose schema may be loaded for long. Not when a file is only checked
    /// again.
    #[test]
    fn what_the_user_does_asks_for_a_look() {
        let looks = |effects: &[Effect]| -> Vec<DatabaseId> {
            effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Recheck(database) => Some(*database),
                    _ => None,
                })
                .collect()
        };
        let mut state = state();
        let run = open(&mut state, 0);
        let opened = analysed_with(&mut state, run, schema(DATABASE, 1));
        assert_eq!(looks(&opened), [DATABASE]);

        let run = run_of(&step(&mut state, Event::Refresh));
        let again = analysed_with(&mut state, run, schema(DATABASE, 1));
        assert_eq!(looks(&again), []);

        let edited = Event::DidChange {
            uri: uri(),
            version: 1,
            text: "select 2;".into(),
        };
        assert_eq!(looks(&step(&mut state, edited)), [DATABASE]);
        let saved = step(&mut state, Event::DidSave { uri: uri() });
        assert_eq!(looks(&saved), [DATABASE]);

        let other = DatabaseId(2);
        let run = run_of(&step(&mut state, Event::Refresh));
        let configured = analysed_with(&mut state, run, schema(other, 1));
        assert_eq!(looks(&configured), [other]);
    }

    /// Round 93 of the `lsp_steps` fuzz target: a database that stayed down past the retries is
    /// tried again when a document that uses it is saved.
    #[test]
    fn a_save_rechecks_the_database() {
        let mut state = state();
        let run = open(&mut state, 0);
        assert!(step(&mut state, Event::DidSave { uri: uri() }).is_empty());
        analysed_with(&mut state, run, schema(DATABASE, 1));
        let saved = step(&mut state, Event::DidSave { uri: uri() });
        assert!(matches!(saved.as_slice(), [Effect::Recheck(DATABASE)]));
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
