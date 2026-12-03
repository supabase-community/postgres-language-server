//! The open documents of a session, their diagnostics runs and what is published for them, as
//! plain data that one task owns and changes one event at a time ([`SessionState::step`]).
//!
//! A step decides everything about an event at once: whether a run's diagnostics are current,
//! what the client gets next, and how the workspace's documents change. The workspace writes are
//! applied in the same step, so the workspace has a file exactly while its document is open here,
//! and a run whose document changed or closed since it started is never published. Nothing else
//! writes the file of an open document: the `pgls/*` requests that write files are refused for
//! one ([`SessionState::has_open`]). The publishes leave in the order the steps decided on, one
//! at a time, and a document has at most one waiting: a newer one replaces it.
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
use pgls_workspace::features::diagnostics::{DatabaseChecks, PullFileDiagnosticsParams};
use pgls_workspace::workspace::{ChangeFileParams, CloseFileParams, OpenFileParams, ProjectKey};
use rustc_hash::FxHashMap;
use tower_lsp_server::ls_types::{self as lsp, Uri};
use tracing::{debug, error};

use crate::documents::Document;
use crate::session::{DebounceDurations, document_path};
use crate::utils;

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
    /// The generation of the next state of a document, see [`Document::generation`].
    next_generation: u64,
    /// The number of the next diagnostics run.
    next_run: u64,
    /// The documents with a publish waiting, oldest first, each once.
    outbox: VecDeque<u32>,
    /// Whether a publish is on its way to the client, see [`Event::Sent`].
    sending: bool,
    /// The check whether the database is reachable, see [`Effect::Probe`].
    probe: Probe,
    /// Whether diagnostics, inlay hints or semantic tokens were computed while the database was
    /// unreachable, so without it. Once a probe finds it reachable, every document is checked
    /// again (#1371).
    checked_without_database: bool,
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
    /// The checks of the debounced run that an edit or a save asked for, and when it starts, see
    /// [`Event::Timer`].
    wanted: Option<(DatabaseChecks, Duration)>,
    /// The version and diagnostics the client gets next for the document, no version and none
    /// for the clear of a close. It is in the outbox exactly when it is `Some`.
    pending: Option<(Option<i32>, Vec<lsp::Diagnostic>)>,
}

/// At most one probe is in flight, and one more waits for it: a burst of publishes probes twice.
#[derive(Clone, Hash)]
enum Probe {
    Idle,
    InFlight,
    /// The probe in flight is answered, then the database of this document is probed again.
    Wanted(Uri),
}

#[derive(Clone, Copy)]
struct Run {
    id: u64,
    /// The generation of the document that the run analyses.
    generation: u64,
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
    /// it failed or its document changed meanwhile. The step converts them with the line index
    /// of the document once it knows that the run analysed its current text: a document closed
    /// and opened again can have the version of the run, but another text.
    Analysed {
        slot: u32,
        run: u64,
        diagnostics: Option<Vec<pgls_diagnostics::serde::Diagnostic>>,
    },
    /// The publish of the last [`Effect::Send`] was written to the client.
    Sent,
    /// The [`Effect::Probe`] in flight found the database reachable or not.
    Probed {
        reachable: bool,
    },
    /// A request of `uri` found the database unreachable, and answered without it.
    AnsweredWithoutDatabase {
        uri: Uri,
    },
}

/// What a step asks the task to do.
pub(crate) enum Effect {
    /// A change of the workspace's documents, which the task applies before the next step.
    Write(Write),
    /// Runs the diagnostics of a document, and sends [`Event::Analysed`] when they are done.
    Analyse(Analyse),
    /// Publishes diagnostics, and sends [`Event::Sent`] when they were written. One is in flight
    /// at a time.
    Send {
        uri: Uri,
        version: Option<i32>,
        diagnostics: Vec<lsp::Diagnostic>,
    },
    /// Checks whether the database of `uri` is reachable, and sends [`Event::Probed`]. One is in
    /// flight at a time.
    Probe { uri: Uri },
    /// Asks the client to request inlay hints and semantic tokens again.
    RefreshEditorFeatures,
}

/// A change of a document of the workspace.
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

    pub(crate) fn apply(
        self,
        workspace: &dyn Workspace,
        project_key: ProjectKey,
    ) -> Result<(), WorkspaceError> {
        let path = PgLSPath::new(document_path(self.uri()));
        match self {
            Write::Open { version, text, .. } => workspace.open_file(OpenFileParams {
                project_key,
                path,
                version,
                content: text,
            }),
            Write::Change { version, text, .. } => workspace.change_file(ChangeFileParams {
                project_key,
                path,
                version,
                content: text,
            }),
            Write::Close { .. } => workspace.close_file(CloseFileParams { project_key, path }),
        }
    }
}

/// A diagnostics run of [`Effect::Analyse`].
#[derive(Clone)]
pub(crate) struct Analyse {
    pub(crate) slot: u32,
    pub(crate) run: u64,
    pub(crate) uri: Uri,
    /// The version of the document when the run started.
    pub(crate) version: i32,
    pub(crate) checks: DatabaseChecks,
}

impl Analyse {
    /// Analyses the document as `workspace` has it now. Its text is that of the run's start
    /// unless a step changed the document since, and then the step drops the result.
    pub(crate) fn execute(
        &self,
        workspace: &dyn Workspace,
        project_key: ProjectKey,
    ) -> Option<Vec<pgls_diagnostics::serde::Diagnostic>> {
        let params = PullFileDiagnosticsParams {
            project_key,
            path: PgLSPath::new(document_path(&self.uri)),
            max_diagnostics: u32::MAX,
            categories: RuleCategoriesBuilder::default().all().build(),
            only: Vec::new(),
            skip: Vec::new(),
            database_checks: self.checks,
        };
        let result = match workspace.pull_file_diagnostics(params) {
            Ok(result) => result,
            Err(err) => {
                error!(
                    "Failed to pull the diagnostics of {}: {err}",
                    self.uri.as_str()
                );
                return None;
            }
        };
        // Stopped by a change of the document or of its settings, which keeps the version, or
        // the step's write of the workspace failed, which left another version. A stopped pull
        // has no diagnostics, which doesn't mean that the document has none: the step that
        // stopped it starts another run, or the refresh after the settings reload does.
        let outdated = result.stopped
            || result
                .version
                .is_some_and(|version| version != self.version);
        (!outdated).then_some(result.diagnostics)
    }
}

impl SessionState {
    /// A state whose diagnostics have positions in `encoding`.
    pub(crate) fn new(debounce: DebounceDurations, encoding: PositionEncoding) -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            by_uri: FxHashMap::default(),
            next_generation: 0,
            next_run: 0,
            outbox: VecDeque::new(),
            sending: false,
            probe: Probe::Idle,
            checked_without_database: false,
            debounce,
            encoding,
        }
    }

    /// Handles `event` at `now`, the time since the session started, and appends what the task
    /// has to do to `effects`, in order. O(1), except for building the line index of a text,
    /// converting the diagnostics of a run, and [`Event::Refresh`] and [`Event::Timer`], which
    /// are O(documents).
    pub(crate) fn step(&mut self, now: Duration, event: Event, effects: &mut Vec<Effect>) {
        match event {
            Event::DidOpen { uri, version, text } => {
                let doc = self.next_document(version, &text);
                let slot = self.slot_of(&uri, &doc);
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                s.open = true;
                s.doc = doc;
                s.wanted = None;
                // A clear that an earlier close left waiting stays: the run below replaces it,
                // or, if the run fails, it clears the diagnostics of the closed document.
                effects.push(Effect::Write(Write::Open { uri, version, text }));
                self.start(slot, DatabaseChecks::Run, effects);
            }
            Event::DidChange { uri, version, text } => {
                let Some(slot) = self.open_slot(&uri) else {
                    debug!("ignoring a change of {}, which isn't open", uri.as_str());
                    return;
                };
                let doc = self.next_document(version, &text);
                let at = now + self.debounce.diagnostics;
                let Some(s) = self.slots.get_mut(slot as usize) else {
                    return;
                };
                s.doc = doc;
                // The run of the old text stays current until the debounce fires, and its
                // diagnostics are dropped. A save waiting for its checks against the database
                // keeps them.
                let checks = match s.wanted {
                    Some((DatabaseChecks::Run, _)) => DatabaseChecks::Run,
                    _ => DatabaseChecks::Reuse,
                };
                s.wanted = Some((checks, at));
                effects.push(Effect::Write(Write::Change { uri, version, text }));
            }
            Event::DidSave { uri } => {
                let Some(slot) = self.open_slot(&uri) else {
                    return;
                };
                let at = now + self.debounce.database_checks;
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    s.wanted = Some((DatabaseChecks::Run, at));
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
                }
                effects.push(Effect::Write(Write::Close { uri }));
                self.publish(slot, (None, Vec::new()), effects);
            }
            Event::Timer => {
                for slot in 0..self.slots.len() {
                    let due = self
                        .slots
                        .get_mut(slot)
                        .and_then(|s| s.wanted.take_if(|(_, at)| *at <= now));
                    if let Some((checks, _)) = due {
                        self.start(slot as u32, checks, effects);
                    }
                }
            }
            Event::Refresh => {
                // A run that still finds the database unreachable is probed after it publishes.
                self.checked_without_database = false;
                self.refresh(effects);
            }
            Event::Analysed {
                slot,
                run,
                diagnostics,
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
                // A run skips the checks against a database it can't reach, and only an edit, a
                // save or a refresh would run them again. A failed connection is backed off, so
                // the probe finds the database unreachable whenever the run did.
                self.probe(uri, effects);
            }
            Event::Sent => {
                self.sending = false;
                self.kick(effects);
            }
            Event::Probed { reachable } => {
                self.probe = match std::mem::replace(&mut self.probe, Probe::Idle) {
                    Probe::Wanted(uri) => {
                        effects.push(Effect::Probe { uri });
                        Probe::InFlight
                    }
                    Probe::Idle | Probe::InFlight => Probe::Idle,
                };
                if !reachable {
                    self.checked_without_database = true;
                } else if std::mem::take(&mut self.checked_without_database) {
                    self.refresh(effects);
                }
            }
            Event::AnsweredWithoutDatabase { uri } => {
                // The database may be back already, which a probe before this didn't know.
                self.checked_without_database = true;
                self.probe(uri, effects);
            }
        }
    }

    /// When the next debounced run is due, see [`Event::Timer`]. O(documents).
    pub(crate) fn next_deadline(&self) -> Option<Duration> {
        self.slots
            .iter()
            .filter_map(|s| s.wanted.map(|(_, at)| at))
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
            pending: None,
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

    fn next_document(&mut self, version: i32, text: &str) -> Document {
        let generation = self.next_generation;
        self.next_generation += 1;
        Document {
            generation,
            version,
            line_index: Arc::new(LineIndex::new(text)),
        }
    }

    /// Checks whether the database of `uri` is reachable, after the probe in flight if there is
    /// one.
    fn probe(&mut self, uri: Uri, effects: &mut Vec<Effect>) {
        self.probe = match self.probe {
            Probe::Idle => {
                effects.push(Effect::Probe { uri });
                Probe::InFlight
            }
            Probe::InFlight | Probe::Wanted(_) => Probe::Wanted(uri),
        };
    }

    /// Runs every open document again, and asks the client to request inlay hints and semantic
    /// tokens again, which may have changed too.
    fn refresh(&mut self, effects: &mut Vec<Effect>) {
        for slot in 0..self.slots.len() {
            if self.slots.get(slot).is_some_and(|s| s.open) {
                self.start(slot as u32, DatabaseChecks::Run, effects);
            }
        }
        effects.push(Effect::RefreshEditorFeatures);
    }

    /// Starts a run of the document in `slot`, which replaces its current run.
    fn start(&mut self, slot: u32, checks: DatabaseChecks, effects: &mut Vec<Effect>) {
        let Some(s) = self.slots.get_mut(slot as usize) else {
            return;
        };
        let id = self.next_run;
        self.next_run += 1;
        s.run = Some(Run {
            id,
            generation: s.doc.generation,
        });
        effects.push(Effect::Analyse(Analyse {
            slot,
            run: id,
            uri: s.uri.clone(),
            version: s.doc.version,
            checks,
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
#[cfg(all(test, feature = "testing"))]
impl SessionState {
    /// Appends the run ids and generations that the documents refer to.
    pub(crate) fn ids(&self, runs: &mut Vec<u64>, generations: &mut Vec<u64>) {
        for (index, s) in self.slots.iter().enumerate() {
            if !self.free.contains(&(index as u32)) {
                generations.push(s.doc.generation);
                runs.extend(s.run.map(|run| run.id));
                generations.extend(s.run.map(|run| run.generation));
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
        (&self.probe, self.checked_without_database).hash(state);
        for (index, s) in self.slots.iter().enumerate() {
            if self.free.contains(&(index as u32)) {
                continue;
            }
            (
                &s.uri,
                s.open,
                rank(generations, s.doc.generation),
                s.doc.version,
            )
                .hash(state);
            s.run
                .map(|run| (rank(runs, run.id), rank(generations, run.generation)))
                .hash(state);
            s.wanted
                .map(|(checks, at)| (checks == DatabaseChecks::Run, at.saturating_sub(now)))
                .hash(state);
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

    use super::*;

    fn uri() -> Uri {
        Uri::from_str("file:///workspace/document.sql").unwrap()
    }

    fn state() -> SessionState {
        SessionState::new(DebounceDurations::default(), PositionEncoding::Utf8)
    }

    fn step(state: &mut SessionState, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        state.step(Duration::ZERO, event, &mut effects);
        effects
    }

    /// Steps `state` at the time of its next deadline.
    fn timer(state: &mut SessionState) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(now) = state.next_deadline() {
            state.step(now, Event::Timer, &mut effects);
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

    fn change(state: &mut SessionState, version: i32) -> Vec<Effect> {
        step(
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
                diagnostics: Some(Vec::new()),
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
        state.snapshot(&uri()).map(|doc| doc.generation)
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
            changed.first(),
            Some(Effect::Write(Write::Change { version: 1, .. }))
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
        let closed = close(&mut state);
        assert!(matches!(
            closed.first(),
            Some(Effect::Write(Write::Close { .. }))
        ));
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
            diagnostics: None,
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
        // Applies the writes of `event`, and returns the run it starts.
        let handle = |state: &mut SessionState, event| {
            let mut run = None;
            for effect in step(state, event) {
                match effect {
                    Effect::Write(write) => write.apply(&workspace, project_key).unwrap(),
                    Effect::Analyse(analyse) => run = Some(analyse),
                    _ => {}
                }
            }
            run
        };
        let open = |text: &str| Event::DidOpen {
            uri: uri(),
            version: 1,
            text: text.into(),
        };

        let first = handle(&mut state, open("select 1;")).unwrap();
        handle(&mut state, Event::DidClose { uri: uri() });
        handle(&mut state, open("select 1;\n\nselect from;\n")).unwrap();
        let diagnostics = first.execute(&workspace, project_key);
        assert!(diagnostics.as_ref().is_some_and(|found| !found.is_empty()));
        let analysed = Event::Analysed {
            slot: first.slot,
            run: first.run,
            diagnostics,
        };
        assert!(step(&mut state, analysed).is_empty());
    }

    /// A change while the checks against the database of a save wait keeps them.
    #[test]
    fn a_change_keeps_the_checks_of_a_save() {
        let mut state = state();
        open(&mut state, 0);
        step(&mut state, Event::DidSave { uri: uri() });
        change(&mut state, 1);
        assert_eq!(
            state.next_deadline(),
            Some(DebounceDurations::default().diagnostics)
        );
        assert!(matches!(
            timer(&mut state).as_slice(),
            [Effect::Analyse(Analyse {
                checks: DatabaseChecks::Run,
                ..
            })]
        ));
        assert_eq!(state.next_deadline(), None);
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
            probes(&step(&mut state, Event::Probed { reachable: false })),
            1
        );
        let back = step(&mut state, Event::Probed { reachable: true });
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
        let back = step(&mut state, Event::Probed { reachable: true });
        assert!(matches!(back.last(), Some(Effect::RefreshEditorFeatures)));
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
