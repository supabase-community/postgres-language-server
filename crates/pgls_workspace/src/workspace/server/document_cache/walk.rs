//! What the walk over a document leaves for the next requests: states to resume it from, the
//! references of the statements it resolved, and the database snapshot and the catalog as one
//! statement sees them.
//!
//! All of it depends on the text before its top-level statement, and the resolved references
//! also on the statement itself, and for a statement that looks at the statements after it, like
//! a trigger function at its triggers, on those. An edit keeps what comes before it, see
//! [`ContentChange`], but not the references of the statements that looked ahead. It
//! also depends on the migration sections before it, and on whether the queries it is in run in
//! an implicit transaction block, which text after it can change, see [`MigrationContext`].

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use pgls_catalog::{Catalog, Snapshot};
use pgls_resolve::{FunctionContext, Reference};
use pgls_text_size::{TextRange, TextSize};
use pgls_walk::{AnalysableStatement, Direction, Unit, WalkState};

#[cfg(debug_assertions)]
use crate::workspace::server::self_check::ScratchWalk;

/// The states a document keeps to resume walks from. Each holds a copy of the catalog's maps of
/// the objects that the file changed before it (the objects themselves are shared), so they are
/// few. A request records two: at its statement, and at the statement of the last edit, which
/// covers typing in a statement with requests after it.
const WALK_CHECKPOINTS_MAX: usize = 4;

/// A statement with the references that the walk resolved in it.
pub(crate) struct ResolvedStatement {
    pub(crate) stmt: AnalysableStatement,
    pub(crate) references: Vec<Reference>,
}

impl ResolvedStatement {
    /// The PL/pgSQL function that the top-level statement of `statements` creates, with the
    /// names it declares, taken from the statements of its body. `statements` are a top-level
    /// statement and those embedded in it, as the workspace's `resolved_statements` returns
    /// them. `None` if it creates none, or no statement of its body was resolved.
    pub(crate) fn plpgsql_function(statements: &[ResolvedStatement]) -> Option<&FunctionContext> {
        statements
            .iter()
            .filter_map(|resolved| resolved.stmt.function.as_ref())
            .find(|function| function.plpgsql.is_some())
    }
}

/// How an edit changed the document, as far as the walk is concerned.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ContentChange {
    /// The length of the text that is the same before and after the edit.
    pub(crate) unchanged: TextSize,
    /// The start of the first top-level statement, before the edit, that isn't the same after
    /// it, or that doesn't end before the change. All statements before it are unchanged.
    pub(crate) first_changed_statement: TextSize,
}

/// The migration sections of a document, and the queries that run in an implicit transaction
/// block, as boundaries in file order. A walk to a statement depends on the boundaries before
/// it. Text after the statement can change them: a `StatementEnd` after it puts it in a query,
/// a statement added to its query makes the query run in an implicit block, and goose's
/// `NO TRANSACTION` applies to the whole file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MigrationContext {
    /// Ordered by offset.
    boundaries: Vec<Boundary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Boundary {
    Section {
        start: TextSize,
        down: bool,
        transaction: bool,
    },
    ImplicitBlockStart(TextSize),
    ImplicitBlockEnd(TextSize),
}

impl Boundary {
    fn offset(&self) -> TextSize {
        match *self {
            Boundary::Section { start, .. } => start,
            Boundary::ImplicitBlockStart(offset) | Boundary::ImplicitBlockEnd(offset) => offset,
        }
    }
}

impl MigrationContext {
    /// The context of `sections`. `statement_ranges` are the ranges of the top-level statements
    /// of the document.
    ///
    /// Cost: O(log statements) per query of the sections.
    pub(crate) fn new(sections: &[Unit], statement_ranges: &[TextRange]) -> Self {
        let mut boundaries: Vec<Boundary> = sections
            .iter()
            .flat_map(|section| {
                std::iter::once(Boundary::Section {
                    start: section.range.start(),
                    down: section.direction == Direction::Down,
                    transaction: section.transaction,
                })
                .chain(section.implicit_blocks(statement_ranges).flat_map(
                    |block| {
                        [
                            Boundary::ImplicitBlockStart(block.start()),
                            Boundary::ImplicitBlockEnd(block.end()),
                        ]
                    },
                ))
            })
            .collect();
        boundaries.sort_unstable_by_key(|boundary| (boundary.offset(), *boundary));
        Self { boundaries }
    }

    /// The first offset from which the two contexts can differ: they have the same boundaries
    /// before it. `None` if they are the same.
    pub(super) fn first_difference(&self, other: &Self) -> Option<TextSize> {
        let same = self
            .boundaries
            .iter()
            .zip(&other.boundaries)
            .take_while(|(this, other)| this == other)
            .count();
        self.boundaries
            .get(same)
            .into_iter()
            .chain(other.boundaries.get(same))
            .map(Boundary::offset)
            .min()
    }
}

#[derive(Default)]
pub(crate) struct WalkCache {
    /// Least recently used first.
    checkpoints: Vec<WalkState>,
    /// The statements of each top-level statement that the walk resolved, by its start: the
    /// top-level statement and those of its function body. Empty for a statement that doesn't
    /// parse, or that has identifier parameters.
    resolved: BTreeMap<TextSize, Arc<[ResolvedStatement]>>,
    /// The database snapshot and the catalog as the statements of one top-level statement see
    /// them.
    snapshot: Option<SnapshotBefore>,
    /// The context of the document that the entries were computed in.
    context: MigrationContext,
    /// The starts of the top-level statements that a walk saw look at the statements after
    /// them, like a trigger function at its triggers, see [`pgls_walk::Lookahead`]. What they
    /// resolved depends on the text after them too, see [`Self::take_resolved`]. The
    /// checkpoints and the snapshots after them don't, see [`pgls_walk::WalkState`].
    looked_ahead: BTreeSet<TextSize>,
    /// Whether an edit kept some of the entries.
    #[cfg(debug_assertions)]
    outlived_an_edit: bool,
    /// The walk that the entries are checked against, see [`WorkspaceServer::check_walk_cache`].
    ///
    /// [`WorkspaceServer::check_walk_cache`]: crate::workspace::server::WorkspaceServer::check_walk_cache
    #[cfg(debug_assertions)]
    pub(crate) scratch: Option<ScratchWalk>,
}

/// The catalog as a statement sees it, and the explicit search path of the session there, which
/// `set search_path` before the statement changes.
#[derive(Clone)]
pub(crate) struct SessionCatalog {
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) search_path: Arc<[String]>,
}

struct SnapshotBefore {
    /// The start of the top-level statement.
    at: TextSize,
    /// Whether it is the snapshot of the statements of its function body, which also see the
    /// function itself.
    in_body: bool,
    snapshot: Arc<Snapshot>,
    /// The catalog that `snapshot` is built from.
    catalog: SessionCatalog,
}

impl WalkCache {
    /// The last checkpoint at or before `at` that fits `sections`.
    pub(crate) fn checkpoint_before(
        &mut self,
        at: TextSize,
        sections: &[Unit],
    ) -> Option<WalkState> {
        let (index, _) = self
            .checkpoints
            .iter()
            .enumerate()
            .filter(|(_, checkpoint)| checkpoint.at() <= at && checkpoint.fits(sections))
            .max_by_key(|(_, checkpoint)| checkpoint.at())?;
        // Most recently used last.
        let checkpoint = self.checkpoints.remove(index);
        self.checkpoints.push(checkpoint.clone());
        Some(checkpoint)
    }

    /// Keeps `state`, replacing a checkpoint at the same statement, and drops the least
    /// recently used one if there are too many.
    pub(crate) fn record_checkpoint(&mut self, state: WalkState) {
        self.checkpoints
            .retain(|checkpoint| checkpoint.at() != state.at());
        if self.checkpoints.len() == WALK_CHECKPOINTS_MAX {
            self.checkpoints.remove(0);
        }
        self.checkpoints.push(state);
    }

    /// A walk saw the top-level statements at `starts` look at the statements after them.
    pub(crate) fn record_looked_ahead(&mut self, starts: impl IntoIterator<Item = TextSize>) {
        self.looked_ahead.extend(starts);
    }

    /// Takes out what the statements resolved that start at `changed` or after it, or that
    /// looked at the statements after them: the text from `changed` on changed.
    ///
    /// Cost: O(log statements) for each statement that looked ahead.
    fn take_resolved(&mut self, changed: TextSize) -> BTreeMap<TextSize, Arc<[ResolvedStatement]>> {
        let mut invalid = self.resolved.split_off(&changed);
        // Nothing that depends on the statements after it is left.
        for at in std::mem::take(&mut self.looked_ahead) {
            invalid.extend(self.resolved.remove_entry(&at));
        }
        invalid
    }

    /// The resolved statements of the top-level statement that starts at `at`.
    pub(crate) fn resolved(&self, at: TextSize) -> Option<Arc<[ResolvedStatement]>> {
        self.resolved.get(&at).cloned()
    }

    pub(crate) fn record_resolved(&mut self, at: TextSize, statements: Arc<[ResolvedStatement]>) {
        self.resolved.insert(at, statements);
        #[cfg(debug_assertions)]
        if let Some(scratch) = &mut self.scratch {
            scratch.uncheck_resolved(at);
        }
    }

    /// The snapshot and the catalog as the statements of the top-level statement at `at` see
    /// them, or the statements of its function body if `in_body`.
    pub(crate) fn snapshot(
        &self,
        at: TextSize,
        in_body: bool,
    ) -> Option<(Arc<Snapshot>, SessionCatalog)> {
        self.snapshot
            .as_ref()
            .filter(|cached| cached.at == at && cached.in_body == in_body)
            .map(|cached| (Arc::clone(&cached.snapshot), cached.catalog.clone()))
    }

    pub(crate) fn record_snapshot(
        &mut self,
        at: TextSize,
        in_body: bool,
        snapshot: Arc<Snapshot>,
        catalog: SessionCatalog,
    ) {
        self.snapshot = Some(SnapshotBefore {
            at,
            in_body,
            snapshot,
            catalog,
        });
    }

    /// Takes out the entries that `context` invalidates, and returns them: those of the
    /// statements from the first boundary where it differs from the context of the entries.
    pub(crate) fn set_context(&mut self, context: &MigrationContext) -> WalkCache {
        let Some(changed) = self.context.first_difference(context) else {
            return WalkCache::default();
        };
        self.context = context.clone();
        self.outlives_an_edit();
        let (checkpoints, invalid) = std::mem::take(&mut self.checkpoints)
            .into_iter()
            .partition(|checkpoint| checkpoint.at() < changed);
        self.checkpoints = checkpoints;
        WalkCache {
            checkpoints: invalid,
            resolved: self.take_resolved(changed),
            snapshot: self.snapshot.take_if(|cached| cached.at >= changed),
            ..WalkCache::default()
        }
    }

    /// Takes out what `change` invalidates, and returns it. A checkpoint, and the snapshot of a
    /// top-level statement, stay valid while the text before their statement and the statements
    /// before it are the same. The resolved statements, and the snapshot of a function body,
    /// also need their statement to be the same. What the statements before the change that
    /// looked at the statements after them resolved is taken out too, see
    /// [`Self::looked_ahead`].
    pub(crate) fn content_changed(&mut self, change: ContentChange) -> WalkCache {
        let before_statement =
            |at: TextSize| at <= change.unchanged && at <= change.first_changed_statement;
        self.outlives_an_edit();
        let (checkpoints, invalid) = std::mem::take(&mut self.checkpoints)
            .into_iter()
            .partition(|checkpoint| before_statement(checkpoint.at()));
        self.checkpoints = checkpoints;
        let snapshot = self.snapshot.take_if(|cached| {
            if cached.in_body {
                cached.at >= change.first_changed_statement
            } else {
                !before_statement(cached.at)
            }
        });
        WalkCache {
            checkpoints: invalid,
            resolved: self.take_resolved(change.first_changed_statement),
            snapshot,
            ..WalkCache::default()
        }
    }

    /// The entries are checked again after the change that is made now.
    fn outlives_an_edit(&mut self) {
        #[cfg(debug_assertions)]
        {
            self.outlived_an_edit = true;
            self.scratch = None;
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.checkpoints.is_empty() && self.resolved.is_empty() && self.snapshot.is_none()
    }

    /// The number of resolved statements and checkpoints.
    pub(crate) fn len(&self) -> (usize, usize) {
        (
            self.resolved
                .values()
                .map(|statements| statements.len())
                .sum(),
            self.checkpoints.len(),
        )
    }
}

/// What the self-checks read, see [`super::super::self_check`].
#[cfg(debug_assertions)]
impl WalkCache {
    pub(crate) fn outlived_an_edit(&self) -> bool {
        self.outlived_an_edit
    }

    pub(crate) fn checkpoints(&self) -> &[WalkState] {
        &self.checkpoints
    }

    pub(crate) fn all_resolved(
        &self,
    ) -> impl Iterator<Item = (TextSize, &Arc<[ResolvedStatement]>)> {
        self.resolved.iter().map(|(at, resolved)| (*at, resolved))
    }

    /// The start of the top-level statement that the snapshot is of, and its catalog, unless it
    /// is the snapshot of a function body.
    pub(crate) fn statement_snapshot(&self) -> Option<(TextSize, Arc<Catalog>)> {
        self.snapshot
            .as_ref()
            .filter(|cached| !cached.in_body)
            .map(|cached| (cached.at, Arc::clone(&cached.catalog.catalog)))
    }
}
