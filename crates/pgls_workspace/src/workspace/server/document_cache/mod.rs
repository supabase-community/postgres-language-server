//! Everything that is cached for a document.
//!
//! - Per statement text: the parse results, with whether the statement is already formatted, and
//!   the tree-sitter trees. An edit only drops what was cached for the statements it removed, see
//!   [`DocumentCache::remove_statements`].
//! - Per generation of the content: the walk input of all statements, which the analysis and the
//!   editor features share, see [`DocumentCache::walk_input`].
//! - Per [`CacheKey`]: what also depends on the settings and the database, like the analysis of
//!   the document. It is dropped when the key changes. When the content changes, the analysis is
//!   kept to resume the next one from, see [`LintCache`].
//!
//! All of it can be recomputed. [`DocumentCache::usage`] says how much a document keeps, and
//! the workspace drops the caches of the least recently used documents when all of them keep more
//! than [`DOCUMENT_CACHE_ENTRIES_MAX`], see [`CacheBudget`].

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use parking_lot::{Mutex, MutexGuard};
use pgls_analyser::AnalysisCheckpoint;
use pgls_catalog::CatalogBase;
use pgls_pretty_print::FormatConfig;
use pgls_query_ext::plpgsql_body::PlpgsqlBody;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{StatementId, analysis::DocumentAnalysis, document::DocumentWalkInput};
use crate::workspace::ProjectKey;

mod budget;
mod lint;
mod parse;
mod tree;
mod walk;

pub(crate) use budget::CacheBudget;
pub(crate) use lint::{LintCache, LintContext, LintResumption};
pub(crate) use parse::{Embedded, ParameterScan, ParseResult, StyleId};
use parse::{ParseEntries, PgQueryStore};
use tree::TreeSitterStore;
pub(crate) use walk::{ContentChange, MigrationContext, ResolvedStatement, WalkCache};

/// The number of cache entries that all open documents keep together, beyond the document in
/// use, see [`DocumentCache::usage`]. When they keep more, the caches of the least recently used
/// documents are dropped, and recomputed when they are used again.
///
/// An entry is a statement's parse result or tree, or the references of a statement, and takes
/// about 10 KB on average (measured on migration files with tables, indexes, SQL functions and
/// queries), so this is about 200 MB. That keeps a few files of several thousand statements
/// fully cached, so that switching between them doesn't parse them again. Without a limit, 20
/// open files of 5,000 statements each kept 2.7 GB.
pub const DOCUMENT_CACHE_ENTRIES_MAX: usize = 20_000;

/// What a walk or lint checkpoint counts as in [`DocumentCache::usage`]. It copies the maps of the
/// objects that the file changed before it, about 100 bytes per object, so a checkpoint after
/// the 5,000 tables of a 20,000-statement file takes about as much as 50 entries.
const CHECKPOINT_ENTRIES: usize = 50;

/// What the caches of an open document hold, for tests of their memory.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentCacheStats {
    /// The distinct statements of the document, including the bodies of SQL functions. The
    /// parse results and trees are keyed by the text of the statement.
    pub statements: usize,
    pub parse_results: usize,
    pub trees: usize,
    pub analysis: bool,
    /// The statements whose references are kept, see [`WalkCache`].
    pub resolved_statements: usize,
    pub walk_checkpoints: usize,
    /// The states the analysis resumes from after an edit, see [`LintCache`].
    pub lint_checkpoints: usize,
}

/// What an edit invalidated in a document's cache, or all of it when the cache is cleared. On a
/// long file, the analysis, the copies of the catalog in the walk checkpoints and the snapshot
/// hold every object the file defines, and dropping them takes tens of milliseconds; dropping the
/// parse results and trees of 20,000 statements takes about 230 ms. So
/// [`StaleEntries::drop_in_background`] drops them off the path of the request.
#[must_use]
pub(crate) struct StaleEntries {
    analysis: Option<Arc<DocumentAnalysis>>,
    walk_input: Option<Arc<DocumentWalkInput>>,
    walk: WalkCache,
    lint: LintCache,
    /// Only taken out by [`DocumentCache::clear`]: an edit drops the parse results and trees of
    /// the statements it removed in place, see [`DocumentCache::remove_statements`].
    parses: ParseEntries,
    trees: FxHashMap<StatementId, Arc<tree_sitter::Tree>>,
}

/// The stack of the thread that drops [`StaleEntries`]. Dropping a statement's tree is recursive
/// like parsing it, so this is the stack that the CLI gives its workers for parsing.
#[cfg(not(target_family = "wasm"))]
const DROP_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The threads that drop [`StaleEntries`] in tests, for [`StaleEntries::join_drop_threads`].
#[cfg(all(feature = "testing", not(target_family = "wasm")))]
static DROP_THREADS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

impl StaleEntries {
    /// Drops the entries on a thread of its own, so that the request doesn't wait for it. If the
    /// thread can't be started, and in WebAssembly, which has no threads, they are dropped right
    /// away.
    pub(crate) fn drop_in_background(self) {
        if self.analysis.is_none()
            && self.walk_input.is_none()
            && self.walk.is_empty()
            && self.lint.is_empty()
            && self.parses.is_empty()
            && self.trees.is_empty()
        {
            return;
        }
        #[cfg(target_family = "wasm")]
        drop(self);
        #[cfg(not(target_family = "wasm"))]
        self.drop_on_thread();
    }

    /// The thread is detached: it only frees memory, so nothing waits for it, and the process
    /// may exit while it runs. Tests keep its handle, see [`Self::join_drop_threads`].
    #[cfg(not(target_family = "wasm"))]
    fn drop_on_thread(self) {
        let spawned = std::thread::Builder::new()
            .name("pgls-cache-drop".into())
            .stack_size(DROP_THREAD_STACK_BYTES)
            .spawn(move || drop(self));
        match spawned {
            #[cfg(feature = "testing")]
            Ok(handle) => DROP_THREADS.lock().push(handle),
            #[cfg(not(feature = "testing"))]
            Ok(_) => {}
            Err(error) => tracing::debug!("Dropped stale cache entries in place: {error}"),
        }
    }

    /// Waits until the entries that were dropped in the background so far are dropped. The
    /// workspace calls it when a test drops it, so that no thread frees trees while the test
    /// process exits.
    #[cfg(all(feature = "testing", not(target_family = "wasm")))]
    pub(crate) fn join_drop_threads() {
        // Held while joining, so that concurrent calls each return after all of them.
        let mut threads = DROP_THREADS.lock();
        for thread in threads.drain(..) {
            // A drop that panicked already printed its panic.
            let _ = thread.join();
        }
    }
}

/// What the caches of a document depend on besides its text.
#[derive(Clone)]
pub(crate) struct CacheKey {
    /// Changes whenever the settings change.
    settings_version: u64,
    /// The project whose settings apply. A file can be opened by several projects, e.g. when
    /// workspace folders are nested.
    project_key: ProjectKey,
    /// The indexed database snapshot. It is built from the snapshot, so its identity is also
    /// that of the snapshot. `None` without a database.
    catalog_base: Option<Arc<CatalogBase>>,
}

impl CacheKey {
    pub(crate) fn new(
        settings_version: u64,
        project_key: ProjectKey,
        catalog_base: Option<Arc<CatalogBase>>,
    ) -> Self {
        Self {
            settings_version,
            project_key,
            catalog_base,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.settings_version == other.settings_version
            && self.project_key == other.project_key
            && match (&self.catalog_base, &other.catalog_base) {
                (Some(this), Some(other)) => Arc::ptr_eq(this, other),
                (None, None) => true,
                _ => false,
            }
    }
}

/// The settings that the output of the formatter depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormatStyle {
    pub(crate) config: FormatConfig,
    /// `format.skipFnBodies`.
    pub(crate) skip_fn_bodies: bool,
}

/// A style with its id, which stands for it in the marks of [`DocumentCache::mark_formatted`].
pub(crate) struct DocumentStyle {
    pub(crate) id: StyleId,
    pub(crate) style: FormatStyle,
}

/// The caches of a document.
pub(crate) struct DocumentCache {
    /// The generation of the document's content that the caches are for, see
    /// [`Document::generation`]. A request on a previous generation, which still runs while the
    /// document changed, reads the parse results and trees, which are keyed by the statement's
    /// text, but doesn't add to them: an edit only drops the statements it removed, so a statement
    /// that only the previous generation has would stay. It neither reads nor writes the
    /// [`KeyedCaches`].
    ///
    /// It changes while [`KeyedCaches`] is locked, and before the statements are dropped.
    ///
    /// [`Document::generation`]: super::document::Document::generation
    generation: AtomicU64,
    parses: PgQueryStore,
    trees: TreeSitterStore,
    /// The style the document was last formatted in, see [`Self::format_style`].
    style: Mutex<Option<Arc<DocumentStyle>>>,
    /// How many statements were printed, to test that formatted ones aren't printed again.
    #[cfg(test)]
    printed_statements: AtomicU64,
    keyed: Mutex<KeyedCaches>,
    /// The walk input of the content of a generation, see [`Self::walk_input`]. Only that of the
    /// current generation is kept.
    walk_input: Mutex<Option<(u64, Arc<DocumentWalkInput>)>>,
    /// Held while building the walk input, so that a request that needs it while another one
    /// builds it waits for that instead of building it too. It isn't `walk_input`, so that an
    /// edit doesn't wait for a build.
    building_walk_input: Mutex<()>,
    /// How often the walk input was built, to test that requests share it.
    #[cfg(test)]
    walk_input_builds: AtomicU64,
    /// Held while analysing, so that concurrent requests wait for one analysis. It isn't
    /// `keyed`: an edit takes that while it holds the documents, and an analysis checks whether
    /// the document changed, which needs the documents.
    analysing: Mutex<()>,
}

/// The caches that are only valid for one [`CacheKey`].
#[derive(Default)]
struct KeyedCaches {
    key: Option<CacheKey>,
    analysis: Option<Arc<DocumentAnalysis>>,
    walk: WalkCache,
    lint: LintCache,
}

impl DocumentCache {
    /// The caches of a document whose content is of `generation`.
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            generation: AtomicU64::new(generation),
            parses: PgQueryStore::new(),
            trees: TreeSitterStore::new(),
            style: Mutex::default(),
            #[cfg(test)]
            printed_statements: AtomicU64::default(),
            keyed: Mutex::default(),
            walk_input: Mutex::default(),
            building_walk_input: Mutex::default(),
            #[cfg(test)]
            walk_input_builds: AtomicU64::default(),
            analysing: Mutex::default(),
        }
    }

    /// The analysis of the content of `generation` for `key`. `analyse` computes it if it isn't
    /// cached, resuming from what the analysis before the last edits left, if anything, see
    /// [`LintCache::resumption`], and recording checkpoints at the starts it is given, see
    /// [`LintCache::checkpoints_to_record`]. It returns `None` if the analysis stopped early,
    /// which isn't cached. `edited` is the start of the top-level statement of the last edit,
    /// and `context` the migration context of the content.
    pub(crate) fn analysis(
        &self,
        key: &CacheKey,
        generation: u64,
        lint: &LintContext,
        context: &MigrationContext,
        edited: Option<pgls_text_size::TextSize>,
        analyse: impl FnOnce(
            Option<LintResumption>,
            Vec<pgls_text_size::TextSize>,
        ) -> Option<(DocumentAnalysis, Vec<AnalysisCheckpoint>)>,
    ) -> Option<Arc<DocumentAnalysis>> {
        let analysing = self.analysing.lock();
        let (resumption, checkpoints, stale) = match self.keyed(key, generation) {
            Some(mut keyed) => {
                if let Some(analysis) = &keyed.analysis {
                    return Some(Arc::clone(analysis));
                }
                let stale = keyed.lint.set_context(context);
                let resumption = keyed.lint.resumption(lint);
                let from = resumption
                    .as_ref()
                    .map_or(pgls_text_size::TextSize::from(0), |resumption| {
                        resumption.from.at()
                    });
                let checkpoints = keyed.lint.checkpoints_to_record(edited, from);
                (resumption, checkpoints, stale)
            }
            None => {
                drop(analysing);
                return analyse(None, Vec::new()).map(|(analysis, _)| Arc::new(analysis));
            }
        };
        StaleEntries {
            analysis: None,
            walk_input: None,
            walk: WalkCache::default(),
            lint: stale,
            parses: ParseEntries::default(),
            trees: FxHashMap::default(),
        }
        .drop_in_background();
        let (analysis, checkpoints) = analyse(resumption, checkpoints)?;
        let analysis = Arc::new(analysis);
        // Unless the content or the key changed meanwhile.
        let mut keyed = self.keyed.lock();
        if self.is_current(generation) && keyed.key.as_ref() == Some(key) {
            keyed.analysis = Some(Arc::clone(&analysis));
            keyed.lint.record(Arc::clone(&analysis), checkpoints);
        }
        drop(keyed);
        drop(analysing);
        Some(analysis)
    }

    /// How much the document keeps, in entries: one per parse result, tree and resolved
    /// statement, see [`DOCUMENT_CACHE_ENTRIES_MAX`], and [`CHECKPOINT_ENTRIES`] per walk and
    /// lint checkpoint.
    pub(crate) fn usage(&self) -> usize {
        let keyed = self.keyed.lock();
        let (resolved, checkpoints) = keyed.walk.len();
        let checkpoints = checkpoints + keyed.lint.checkpoints();
        drop(keyed);
        self.parses.len() + self.trees.len() + resolved + checkpoints * CHECKPOINT_ENTRIES
    }

    /// Takes everything that is cached out, for the caller to drop, see
    /// [`StaleEntries::drop_in_background`]. It is recomputed when it is needed again.
    pub(crate) fn clear(&self) -> StaleEntries {
        let keyed = std::mem::take(&mut *self.keyed.lock());
        StaleEntries {
            analysis: keyed.analysis,
            walk_input: self.walk_input.lock().take().map(|(_, input)| input),
            walk: keyed.walk,
            lint: keyed.lint,
            parses: self.parses.take(),
            trees: self.trees.take(),
        }
    }

    /// What the caches hold for a document with the top-level statements `statements`. The
    /// statements of a function body are counted if they are cached.
    pub(crate) fn stats(&self, statements: &FxHashSet<StatementId>) -> DocumentCacheStats {
        let embedded: usize = statements
            .iter()
            .filter_map(|id| self.parses.cached_embedded_len(id))
            .sum();
        let statements = statements.len() + embedded;
        let keyed = self.keyed.lock();
        let (resolved_statements, walk_checkpoints) = keyed.walk.len();
        DocumentCacheStats {
            statements,
            parse_results: self.parses.len(),
            trees: self.trees.len(),
            analysis: keyed.analysis.is_some(),
            resolved_statements,
            walk_checkpoints,
            lint_checkpoints: keyed.lint.checkpoints(),
        }
    }

    /// The cached analysis, whatever its key.
    #[cfg(all(test, feature = "db"))]
    pub(crate) fn cached_analysis(&self) -> Option<Arc<DocumentAnalysis>> {
        self.keyed.lock().analysis.clone()
    }

    /// The caches for `key`, emptied first if they were for another key. `None` if they are for
    /// another generation of the content.
    fn keyed(&self, key: &CacheKey, generation: u64) -> Option<MutexGuard<'_, KeyedCaches>> {
        let mut keyed = self.keyed.lock();
        if !self.is_current(generation) {
            return None;
        }
        if keyed.key.as_ref() != Some(key) {
            *keyed = KeyedCaches {
                key: Some(key.clone()),
                ..KeyedCaches::default()
            };
        }
        Some(keyed)
    }

    /// Runs `f` on what the walks over the content of `generation` left for `key`, without what
    /// was computed in another migration `context`, see [`WalkCache::set_context`]. It is not
    /// held while walking, so that requests on the same document don't wait for each other. A
    /// request on a previous generation gets an empty cache, which is dropped.
    pub(crate) fn with_walk<R>(
        &self,
        key: &CacheKey,
        generation: u64,
        context: &MigrationContext,
        f: impl FnOnce(&mut WalkCache) -> R,
    ) -> R {
        let Some(mut keyed) = self.keyed(key, generation) else {
            return f(&mut WalkCache::default());
        };
        let stale = keyed.walk.set_context(context);
        let result = f(&mut keyed.walk);
        drop(keyed);
        StaleEntries {
            analysis: None,
            walk_input: None,
            walk: stale,
            lint: LintCache::default(),
            parses: ParseEntries::default(),
            trees: FxHashMap::default(),
        }
        .drop_in_background();
        result
    }

    /// The walk input of the content of `generation`. `build` builds it if it isn't cached, or
    /// another request builds it, which this one waits for; `None` if it stopped early. It is
    /// kept if `generation` is still the current one.
    ///
    /// Cost: an `Arc` clone if it is cached.
    pub(crate) fn walk_input(
        &self,
        generation: u64,
        build: impl FnOnce() -> Option<DocumentWalkInput>,
    ) -> Option<Arc<DocumentWalkInput>> {
        let cached = || {
            self.walk_input
                .lock()
                .as_ref()
                .filter(|(cached, _)| *cached == generation)
                .map(|(_, input)| Arc::clone(input))
        };
        if let Some(input) = cached() {
            return Some(input);
        }
        let building = self.building_walk_input.lock();
        if let Some(input) = cached() {
            return Some(input);
        }
        #[cfg(test)]
        self.walk_input_builds.fetch_add(1, Ordering::Relaxed);
        let input = Arc::new(build()?);
        // Checked under the lock, so that an edit, which changes the generation before it takes
        // the input out, either takes this one out or keeps it from being stored.
        let mut cached = self.walk_input.lock();
        if self.is_current(generation) {
            *cached = Some((generation, Arc::clone(&input)));
        }
        drop(cached);
        drop(building);
        Some(input)
    }

    /// How often the walk input was built, see [`Self::walk_input`].
    #[cfg(test)]
    pub(crate) fn walk_input_builds(&self) -> u64 {
        self.walk_input_builds.load(Ordering::Relaxed)
    }

    /// Whether `generation` is the generation of the content the caches are for.
    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Acquire) == generation
    }

    /// The document's content changed to `generation`. Takes out what `change` invalidates, see
    /// [`WalkCache::content_changed`] and [`LintCache::content_changed`], and the analysis, which
    /// the [`LintCache`] keeps. [`Self::remove_statements`] then drops what was cached for the
    /// statements that the change removed.
    pub(crate) fn content_changed(&self, change: ContentChange, generation: u64) -> StaleEntries {
        let mut keyed = self.keyed.lock();
        self.generation.store(generation, Ordering::Release);
        StaleEntries {
            analysis: keyed.analysis.take(),
            // After the generation changed, so that a build of the previous one isn't kept, see
            // `Self::walk_input`.
            walk_input: self.walk_input.lock().take().map(|(_, input)| input),
            walk: keyed.walk.content_changed(change),
            lint: keyed.lint.content_changed(change),
            parses: ParseEntries::default(),
            trees: FxHashMap::default(),
        }
    }

    /// The tree of the statement `id` of the content of `generation`, or why it doesn't parse.
    pub(crate) fn parse(&self, id: &StatementId, generation: u64) -> Arc<ParseResult> {
        self.parses
            .get_or_cache_ast(id, || self.is_current(generation))
    }

    /// `style` with its id, for [`Self::mark_formatted`] and [`Self::is_formatted`]. Another style
    /// than the last one gets a new id, also one that the document had before, so what was marked
    /// for the others no longer counts. An id would only be used again after 2^32 changes of the
    /// style.
    pub(crate) fn format_style(&self, style: FormatStyle) -> Arc<DocumentStyle> {
        let mut current = self.style.lock();
        let id = match &*current {
            Some(current) if current.style == style => return Arc::clone(current),
            Some(current) => current.id.next(),
            None => StyleId::FIRST,
        };
        let style = Arc::new(DocumentStyle { id, style });
        *current = Some(Arc::clone(&style));
        style
    }

    /// Remembers that the statement `id` is formatted, see [`PgQueryStore::mark_formatted`]. It
    /// only depends on the text of the statement, so a request on a previous generation may too.
    pub(crate) fn mark_formatted(&self, id: &StatementId, style: StyleId) {
        self.parses.mark_formatted(id, style);
    }

    /// Whether the statement `id` was marked with [`Self::mark_formatted`] for `style`.
    pub(crate) fn is_formatted(&self, id: &StatementId, style: StyleId) -> bool {
        self.parses.is_formatted(id, style)
    }

    /// Counts a statement that the formatter prints.
    #[cfg(test)]
    pub(crate) fn count_printed_statement(&self) {
        self.printed_statements.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn printed_statements(&self) -> u64 {
        self.printed_statements.load(Ordering::Relaxed)
    }

    /// What the scan of the statement `id` for client-side parameters found, see
    /// [`PgQueryStore::get_or_cache_parameters`].
    pub(crate) fn parameters(&self, id: &StatementId, generation: u64) -> ParameterScan {
        self.parses
            .get_or_cache_parameters(id, || self.is_current(generation))
    }

    /// The body of the PL/pgSQL function that `id` creates, or of the PL/pgSQL `DO` block it is,
    /// split and compiled, see [`PgQueryStore::get_or_cache_plpgsql`].
    pub(crate) fn plpgsql(&self, id: &StatementId, generation: u64) -> Option<Arc<PlpgsqlBody>> {
        self.parses
            .get_or_cache_plpgsql(id, || self.is_current(generation))
    }

    /// The statements embedded in the top-level statement `id`, see
    /// [`PgQueryStore::get_or_cache_embedded`].
    pub(crate) fn embedded(&self, id: &StatementId, generation: u64) -> Arc<[Embedded]> {
        self.parses
            .get_or_cache_embedded(id, || self.is_current(generation))
    }

    /// The tree-sitter tree of the statement `id`.
    pub(crate) fn tree(&self, id: &StatementId, generation: u64) -> Arc<tree_sitter::Tree> {
        self.trees
            .get_or_cache_tree(id, || self.is_current(generation))
    }

    /// The tree-sitter tree of the statement `id`, which isn't cached: `id` isn't a statement of
    /// the document, see [`Document::completion_statement`](super::Document::completion_statement).
    pub(crate) fn uncached_tree(&self, id: &StatementId) -> Arc<tree_sitter::Tree> {
        self.trees.get_or_cache_tree(id, || false)
    }

    /// Drops what is cached for the top-level statements with the texts `removed`, and for the
    /// statements of their function bodies. Called after [`Self::content_changed`], with the
    /// statements that the change removed from the document.
    pub(crate) fn remove_statements<'a>(&self, removed: impl IntoIterator<Item = &'a str>) {
        for text in removed {
            let statement = StatementId::new(text);
            for embedded in self.parses.remove(&statement) {
                self.trees.remove(&embedded);
            }
            self.trees.remove(&statement);
        }
        self.parses.shrink();
        self.trees.shrink();
    }
}

#[cfg(all(test, feature = "testing", not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn joining_the_drop_threads_waits_for_the_drop() {
        let cache = DocumentCache::new(0);
        let tree = cache.tree(&StatementId::new("select 1;"), 0);

        cache.clear().drop_in_background();
        StaleEntries::join_drop_threads();
        assert_eq!(Arc::strong_count(&tree), 1);
    }
}
