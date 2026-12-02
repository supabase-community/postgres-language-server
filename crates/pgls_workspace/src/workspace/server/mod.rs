use std::{
    collections::HashMap,
    num::NonZeroU64,
    panic::RefUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(feature = "db")]
use crate::features::code_actions::execute_statement::{
    execution,
    running::{RUNNING_STATEMENTS_MAX, RunningStatements},
};
#[cfg(feature = "db")]
use crate::features::diagnostics::DatabaseChecks;
#[cfg(feature = "db")]
use analyser::AnalyserVisitorBuilder;
use analysis::AnalysisRequest;
#[cfg(feature = "db")]
use analysis::DocumentAnalysis;
#[cfg(feature = "db")]
use connection_manager::ConnectionManager;
use document::Document;
use document_cache::{CacheBudget, CacheKey};
pub use document_cache::{DOCUMENT_CACHE_ENTRIES_MAX, DocumentCacheStats};
#[cfg(feature = "db")]
use document_cache::{DatabaseDiagnostics, DatabaseResults, StatementDatabaseResult};
#[cfg(feature = "db")]
use futures::{StreamExt, TryStreamExt, stream};
use parking_lot::{Mutex, RwLock};
#[cfg(feature = "db")]
use pgls_analyse::AnalysisFilter;
use pgls_catalog::CatalogBase;
#[cfg(feature = "db")]
use pgls_lexer::convert_to_positional_params_with_metadata;
#[cfg(feature = "db")]
use runtime::WorkspaceRuntime;

use pgls_analyser::FileKind;
use pgls_catalog::Snapshot;
use pgls_configuration::inlay_hints::ParameterNameHints;
use pgls_diagnostics::{
    Diagnostic, DiagnosticExt, Error, Severity, serde::Diagnostic as SDiagnostic,
};
use pgls_fs::{ConfigName, PgLSPath};
use pgls_migrations::MigrationTool;
#[cfg(not(feature = "db"))]
use pgls_suppressions::PendingDiagnostic;
use pgls_templating::Template;
use pgls_text_size::{TextRange, TextSize};
#[cfg(feature = "db")]
use pgls_typecheck::TypecheckParams;
use pgls_workspace_macros::ignored_path;
use snapshot_manager::SnapshotManager;
use tracing::{debug, info};

use crate::{
    WorkspaceError,
    features::{
        code_actions::{
            self, CodeAction, CodeActionsParams, CodeActionsResult, ExecuteStatementParams,
            ExecuteStatementResult, FixFileParams, FixFileResult,
        },
        completions::{CompletionsResult, GetCompletionsParams, get_statement_for_completions},
        diagnostics::{
            CheckDatabaseConnectionParams, CheckDatabaseConnectionResult, PullDiagnosticsResult,
            PullFileDiagnosticsParams,
        },
        format::{PullFileFormattingParams, PullFormattingResult},
        inlay_hints::{InlayHint, PullInlayHintsParams, PullInlayHintsResult},
        on_hover::{OnHoverParams, OnHoverResult},
        semantic_tokens::{PullSemanticTokensParams, PullSemanticTokensResult, SemanticToken},
    },
    settings::{Settings, WorkspaceSettings, WorkspaceSettingsHandle, WorkspaceSettingsHandleMut},
};

#[cfg(feature = "db")]
use super::SchemaCacheScope;
use super::{
    FindProjectParams, GetFileContentParams, InvalidateSchemaCacheParams, IsPathIgnoredParams,
    NestedSettingsError, OpenFileParams, ProjectKey, RegisterProjectFolderParams, ServerInfo,
    UnregisterProjectFolderParams, UpdateNestedSettingsParams, UpdateNestedSettingsResult,
    UpdateSettingsParams, Workspace,
};

pub use statement_identifier::StatementId;

mod analyser;
mod analysis;
#[cfg(feature = "db")]
mod backoff;
#[cfg(feature = "db")]
pub use backoff::BackoffDurations;
#[cfg(feature = "db")]
mod connection_key;
#[cfg(feature = "db")]
use crate::settings::DatabaseSettings;
#[cfg(feature = "db")]
use connection_key::ConnectionKey;
#[cfg(feature = "db")]
mod connection_manager;
#[cfg(feature = "db")]
pub(crate) use connection_manager::DatabasePools;
pub(crate) mod document;
mod document_cache;
mod formatting;
#[cfg(feature = "db")]
mod last_used;
#[cfg(feature = "db")]
mod pgpass;
#[cfg(feature = "db")]
mod runtime;
mod snapshot_manager;
mod sql_function;
mod statement_identifier;
mod walk;

pub struct WorkspaceServer {
    /// global settings object for this workspace
    settings: RwLock<WorkspaceSettings>,

    /// The open documents. Requests work on an `Arc` of a document, so that an edit doesn't wait
    /// for them; it copies the document if a request still uses it.
    documents: RwLock<HashMap<PgLSPath, Arc<Document>>>,

    /// The database snapshots, loaded from a database connection or from JSON
    snapshot: SnapshotManager,

    /// The indexed database snapshot the catalog starts from
    catalog_base: Mutex<Option<Arc<CatalogBase>>>,

    /// Incremented whenever the settings change, see [`CacheKey`].
    settings_version: AtomicU64,

    /// What the caches of the open documents keep together, see
    /// [`DOCUMENT_CACHE_ENTRIES_MAX`].
    document_caches: CacheBudget<PgLSPath>,

    #[cfg(feature = "db")]
    connection: ConnectionManager,

    /// Where the database queries run
    #[cfg(feature = "db")]
    runtime: Arc<WorkspaceRuntime>,

    /// The statements that are being executed, to cancel them
    #[cfg(feature = "db")]
    running_statements: RunningStatements,

    /// The statements that the editor walks visited, to test that they resume from
    /// checkpoints.
    #[cfg(test)]
    walked_statements: std::sync::atomic::AtomicUsize,
}

/// The `Workspace` object is long-lived, so we want it to be able to cross
/// unwind boundaries.
/// In return, we have to make sure operations on the workspace either do not
/// panic, of that panicking will not result in any broken invariant (it would
/// not result in any undefined behavior as catching an unwind is safe, but it
/// could lead too hard to debug issues)
impl RefUnwindSafe for WorkspaceServer {}

impl Default for WorkspaceServer {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceServer {
    /// Create a new [Workspace]. Its database queries run on a runtime of its own, which it
    /// creates on first use.
    #[cfg(feature = "db")]
    pub fn new() -> Self {
        Self::with_backoff(BackoffDurations::default())
    }

    /// Create a new [Workspace] that waits `backoff` before it retries a database connection or
    /// snapshot that failed. Tests set it short.
    #[cfg(feature = "db")]
    pub fn with_backoff(backoff: BackoffDurations) -> Self {
        let runtime = Arc::new(WorkspaceRuntime::default());
        Self {
            settings: RwLock::default(),
            documents: RwLock::new(HashMap::new()),
            snapshot: SnapshotManager::new(Arc::clone(&runtime), backoff),
            catalog_base: Mutex::default(),
            settings_version: AtomicU64::default(),
            document_caches: CacheBudget::new(DOCUMENT_CACHE_ENTRIES_MAX),
            connection: ConnectionManager::new(backoff),
            runtime,
            running_statements: RunningStatements::default(),
            #[cfg(test)]
            walked_statements: Default::default(),
        }
    }

    /// Create a new [Workspace] without database support
    #[cfg(not(feature = "db"))]
    pub fn new() -> Self {
        Self {
            settings: RwLock::default(),
            documents: RwLock::new(HashMap::new()),
            snapshot: SnapshotManager::new(),
            catalog_base: Mutex::default(),
            settings_version: AtomicU64::default(),
            document_caches: CacheBudget::new(DOCUMENT_CACHE_ENTRIES_MAX),
            #[cfg(test)]
            walked_statements: Default::default(),
        }
    }

    /// Provides a reference to the current settings
    fn workspaces(&self) -> WorkspaceSettingsHandle<'_> {
        WorkspaceSettingsHandle::new(&self.settings)
    }

    fn workspaces_mut(&self) -> WorkspaceSettingsHandleMut<'_> {
        let handle = WorkspaceSettingsHandleMut::new(&self.settings);
        // While the settings are locked, so that nothing is cached with the old settings under
        // the new version. Whoever reads the new version then waits for the lock to read the
        // settings, see `migration_tool`.
        self.settings_version.fetch_add(1, Ordering::AcqRel);
        handle
    }

    /// What the caches of the open document at `path` hold, for tests of their memory.
    #[doc(hidden)]
    pub fn document_cache_stats(&self, path: &PgLSPath) -> Option<DocumentCacheStats> {
        let documents = self.documents.read();
        documents.get(path).map(|doc| doc.cache_stats())
    }

    /// The open document at `path`. The lock of the documents is only held to look it up.
    fn document(&self, path: &PgLSPath) -> Result<Arc<Document>, WorkspaceError> {
        let documents = self.documents.read();
        documents
            .get(path)
            .cloned()
            .ok_or_else(WorkspaceError::not_found)
    }

    /// Whether a request on `doc` should stop: the client cancelled it, or changed the document
    /// at `path` while it was running, so its result would be outdated.
    pub(super) fn should_stop<'a>(
        &'a self,
        path: &'a PgLSPath,
        doc: &'a Document,
    ) -> impl Fn() -> bool + 'a {
        move || crate::cancellation::is_cancelled() || self.is_outdated(path, doc)
    }

    /// Whether `doc` is no longer the content of the document at `path`, e.g. because the client
    /// changed it while a request was running.
    pub(super) fn is_outdated(&self, path: &PgLSPath, doc: &Document) -> bool {
        let documents = self.documents.read();
        documents
            .get(path)
            .is_none_or(|current| current.generation() != doc.generation())
    }

    /// Records what the caches of the document at `path` keep after a request, and drops the
    /// caches of the least recently used other documents to stay within
    /// [`DOCUMENT_CACHE_ENTRIES_MAX`], off the thread of the request. The document of the request
    /// is never dropped, so a single file larger than the budget stays cached while it is used.
    fn charge_document_caches(&self, path: &PgLSPath, doc: &Document) {
        let evicted = self.document_caches.record(path, doc.cache().usage());
        if evicted.is_empty() {
            return;
        }
        let documents = self.documents.read();
        for evicted in evicted {
            if let Some(doc) = documents.get(&evicted) {
                tracing::debug!(
                    "Dropping the caches of {} to keep at most {} cache entries",
                    evicted.display(),
                    self.document_caches.max()
                );
                doc.cache().clear().drop_in_background();
            }
        }
    }

    /// The database snapshot of the database in `settings`, if it is reachable or a snapshot was
    /// loaded from JSON.
    fn database_snapshot(&self, settings: &Settings) -> Option<Arc<Snapshot>> {
        #[cfg(feature = "db")]
        let snapshot = self
            .connection
            .with_pool(&settings.db, |pool| self.snapshot.load(pool))
            .and_then(Result::ok);

        #[cfg(not(feature = "db"))]
        let snapshot = {
            let _ = settings;
            self.snapshot.get()
        };

        snapshot
    }

    /// What the caches of a document of `project_key` depend on besides its text, when the
    /// analysis starts from `snapshot`.
    fn cache_key(&self, project_key: ProjectKey, snapshot: Option<&Arc<Snapshot>>) -> CacheKey {
        CacheKey::new(
            self.settings_version.load(Ordering::Relaxed),
            project_key,
            snapshot.map(|snapshot| self.catalog_base(snapshot)),
        )
    }

    /// Load schema from JSON string.
    /// This allows setting a database snapshot without a database connection.
    pub fn set_schema_json(&self, json: &str) -> Result<(), WorkspaceError> {
        self.snapshot.set(json)
    }

    /// Clear the schema.
    pub fn clear_schema(&self) {
        self.snapshot.clear();
    }

    /// Split raw SQL into byte ranges of individual statements.
    pub fn split_statements(&self, sql: &str) -> Vec<TextRange> {
        pgls_statement_splitter::split(sql).ranges
    }

    /// Get a clone of the current schema.
    pub fn get_schema(&self) -> Option<Arc<Snapshot>> {
        self.snapshot.get()
    }

    /// Drops the pools, failures and snapshots of the connections that no settings of any project
    /// use any more, after a configuration changed or a project was removed. Otherwise every
    /// database a configuration ever pointed at would stay in memory until the server stops.
    #[cfg(feature = "db")]
    fn drop_unused_connections(&self) {
        let used: std::collections::HashSet<ConnectionKey> = self
            .workspaces()
            .as_ref()
            .every_settings()
            .filter(|settings| settings.db.enable_connection)
            .map(|settings| ConnectionKey::from(&settings.db))
            .collect();
        self.connection.retain(|key| used.contains(key));
        self.snapshot.retain(|key| used.contains(key));
    }

    #[cfg(not(feature = "db"))]
    fn drop_unused_connections(&self) {}

    /// Check whether a file is ignored by the settings of its project that apply to it
    fn is_ignored(&self, project_key: ProjectKey, path: &Path) -> bool {
        // Never ignore config files regardless `include`/`ignore`
        if self.is_config_file(path) {
            return false;
        }

        let settings = self.workspaces();
        let Some(settings) = settings.settings_for(project_key, path) else {
            return false;
        };

        // Apply top-level `include`/`ignore`
        settings.files.is_ignored(settings.path())
            || is_ignored_by_migration_settings(&settings, path)
    }

    /// The migration tool, the template syntax and `files.maxSize` of the settings that apply to
    /// the file, and the version of the settings they are from.
    fn file_settings(
        &self,
        project_key: ProjectKey,
        path: &Path,
    ) -> (u64, MigrationTool, Template, NonZeroU64) {
        // Read before the settings, so that settings that change in between make the version
        // older than the tool, and the document gets the tool again on the next request.
        let settings_version = self.settings_version.load(Ordering::Acquire);
        let workspaces = self.workspaces();
        let path_settings = workspaces.settings_for(project_key, path);
        // The `include` and `ignore` globs match the path that the settings resolved.
        let template = path_settings.as_ref().map_or(Template::None, |settings| {
            settings.templating.template_of(settings.path())
        });
        let settings = path_settings.map(|settings| settings.settings());
        let tool = settings
            .and_then(|settings| settings.migrations.as_ref())
            .map(|migrations| migrations.tool)
            .unwrap_or_default();
        let max_size = settings.map_or(
            pgls_configuration::files::DEFAULT_FILE_SIZE_LIMIT,
            |settings| settings.files.max_size,
        );
        (settings_version, tool, template, max_size)
    }

    /// Gives the open document at `path` the migration tool and size limit of the current settings
    /// of `project_key`, if the settings changed since it got its tool or the file belongs to
    /// another project now, e.g. after the workspace folders changed. Requests call it before
    /// they take the document or lock the settings, since it locks the documents for writing.
    ///
    /// Checking on every request, rather than going through the open documents when the settings
    /// change, also covers a document that is opened while the settings change: it keeps the
    /// version of the settings that it read the tool from.
    fn refresh_migration_tool(&self, project_key: ProjectKey, path: &PgLSPath) {
        let is_current = |doc: &Arc<Document>| {
            doc.has_migration_tool_of(project_key, self.settings_version.load(Ordering::Acquire))
        };
        if self.documents.read().get(path).is_none_or(is_current) {
            return;
        }
        // Neither the documents nor the settings are locked while taking the other lock.
        let settings = self.file_settings(project_key, path);
        self.apply_file_settings(project_key, path, settings);
    }

    /// Gives the open document at `path` `settings` of [`WorkspaceServer::file_settings`], unless
    /// it got them, or newer ones, since they were read: concurrent requests read the same
    /// settings, and one that read them before a change can lock the documents after a request
    /// that read the new ones. Each new generation stops the requests that run on the document,
    /// including one that read it after the settings changed and that nothing starts again.
    fn apply_file_settings(
        &self,
        project_key: ProjectKey,
        path: &PgLSPath,
        (settings_version, migration_tool, template, max_size): (
            u64,
            MigrationTool,
            Template,
            NonZeroU64,
        ),
    ) {
        let mut documents = self.documents.write();
        // A request that still works with the previous tool keeps its copy, and stops since it
        // is outdated.
        let stale = documents
            .get_mut(path)
            .filter(|doc| !doc.has_settings_since(project_key, settings_version))
            .map(|doc| {
                Arc::make_mut(doc).set_settings(
                    project_key,
                    settings_version,
                    migration_tool,
                    template,
                    max_size,
                )
            });
        drop(documents);
        if let Some(stale) = stale {
            stale.drop_in_background();
        }
    }

    /// The refactors offered at `position`: expanding a `*` into its columns. `settings` are the
    /// ones of the file.
    fn refactor_code_actions(
        &self,
        project_key: ProjectKey,
        path: &PgLSPath,
        settings: Option<&Settings>,
        doc: &Document,
        position: TextSize,
    ) -> Vec<CodeAction> {
        // Code actions are requested whenever the cursor moves, so don't resolve the file unless
        // the cursor is on a `*` of a select list.
        let content = doc.get_document_content();
        if !code_actions::expand_star::is_at_star(content, position) {
            return Vec::new();
        }

        #[cfg(feature = "db")]
        let snapshot = settings.and_then(|settings| {
            self.connection
                .with_pool(&settings.db, |pool| self.snapshot.load(pool))
                .and_then(Result::ok)
        });

        #[cfg(not(feature = "db"))]
        let snapshot = self.snapshot.get();

        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let request = self.editor_request(project_key, path, settings, snapshot, doc);
        let (stmt_start, references) = self.references_at(&request, doc, position);
        references
            .iter()
            .filter_map(|reference| {
                code_actions::expand_star::expand_star_action(reference, content, stmt_start)
            })
            .collect()
    }

    /// Diagnostics from the database: EXPLAIN for top-level statements whose references are all
    /// unchanged database objects, and plpgsql_check. With [`DatabaseChecks::Run`] it checks the
    /// statements, reusing plpgsql_check's diagnostics of the functions it checked with the same
    /// snapshot and settings, and keeps the results of each one in the document, with
    /// [`DatabaseChecks::Reuse`] it returns what the last run found for the statements that are
    /// unchanged since.
    ///
    /// `None` if `should_stop` stopped it: no new check starts then, and the ones that run
    /// finish, since a query can't be stopped half way through.
    #[cfg(feature = "db")]
    fn database_diagnostics(
        &self,
        settings: &DatabaseCheckSettings,
        path: &PgLSPath,
        doc: &Document,
        analysis: &DocumentAnalysis,
        checks: DatabaseChecks,
        should_stop: &dyn Fn() -> bool,
    ) -> Result<Option<DatabaseDiagnostics>, WorkspaceError> {
        // The statements that a run checks: the top-level ones outside the migration sections
        // that aren't linted. A reuse reads the results of the same ones, so that the occurrences
        // of a statement match and the current sections apply.
        let checked_statements = || {
            doc.top_level_statements()
                .filter(|(_, range)| !analysis.is_skipped(range.start()))
        };
        if checks == DatabaseChecks::Reuse {
            return Ok(Some(
                doc.cache().database_results().reuse(checked_statements()),
            ));
        }

        let typecheck_enabled = settings.typecheck;
        let plpgsql_check = settings.plpgsql_check.clone();
        if !typecheck_enabled && !plpgsql_check.enabled {
            doc.cache()
                .set_database_results(DatabaseResults::default(), doc.generation());
            return Ok(Some(DatabaseDiagnostics::default()));
        }

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let db_diagnostics = self.connection.with_pools(&settings.db, |pools| {
            let pool = &pools.pool;
            let snapshot = self.snapshot.load(pool)?;
            // plpgsql_check finds the same for an unchanged function with the same snapshot and
            // settings, so the last run's diagnostics are reused.
            let reuse_plpgsql_check = doc
                .cache()
                .database_results()
                .checked_with
                .as_ref()
                .is_some_and(|(checked, settings)| {
                    std::sync::Weak::ptr_eq(checked, &Arc::downgrade(&snapshot))
                        && *settings == plpgsql_check
                });
            // Only top-level statements are checked: the static typecheck rules cover the
            // statements of SQL function bodies, whose parameters they resolve.
            let input = doc
                .statements()
                .filter(|stmt| !stmt.id().is_child() && !analysis.is_skipped(stmt.range().start()))
                .map(|stmt| {
                    let range = stmt.range();
                    let ast = doc.parse(&stmt).as_ref().as_ref().ok().cloned();
                    let cst = doc.tree(&stmt);
                    let statement = analysis.statement(range).cloned();
                    let reused = reuse_plpgsql_check
                        .then(|| {
                            doc.cache()
                                .database_results()
                                .plpgsql_check_diagnostics(stmt.id())
                        })
                        .flatten();
                    (stmt.id().clone(), range, ast, cst, statement, reused)
                })
                .collect::<Vec<_>>();
            let checked_with = (Arc::downgrade(&snapshot), plpgsql_check.clone());
            let pool = pool.clone();
            // The typecheck prepares statements, which the statement pool's connections don't
            // cache, see `TypecheckParams::conn`.
            let statement_pool = pools.statement_pool.clone();
            let path = path.clone();
            let stopped = Arc::clone(&stop);

            self.runtime
                .run_until(
                    async move {
                        stream::iter(input)
                            .take_while(move |_| {
                                std::future::ready(!stopped.load(Ordering::Relaxed))
                            })
                            .map(|(id, range, ast, cst, statement, reused)| {
                                let pool = pool.clone();
                                let statement_pool = statement_pool.clone();
                                let path = path.clone();
                                let snapshot = Arc::clone(&snapshot);
                                let plpgsql_check = plpgsql_check.clone();

                                async move {
                                    let mut result = StatementDatabaseResult::default();
                                    // The spans are relative to the statement, see `DatabaseResults`.
                                    let relative = |span: TextRange| {
                                        span.checked_sub(range.start())
                                            .unwrap_or(TextRange::up_to(range.len()))
                                    };
                                    let path = path.as_path().display().to_string();
                                    let Some(ast) = ast else {
                                        return Ok((id, range, result));
                                    };

                                    let statement = statement.filter(|statement| {
                                        typecheck_enabled && statement.database_only
                                    });
                                    if let Some(statement) = statement {
                                        let conversion = convert_to_positional_params_with_metadata(
                                            id.content(),
                                        );

                                        if !conversion.has_identifier_parameters {
                                            let typecheck =
                                                pgls_typecheck::check_sql(TypecheckParams {
                                                    conn: &statement_pool,
                                                    sql: conversion.sql.as_str(),
                                                    ast: &ast,
                                                    tree: &cst,
                                                    search_path: &statement.search_path,
                                                    duplicate_assignments_reported: statement
                                                        .reported_database_error,
                                                })
                                                .await?;

                                            if let Some(diagnostic) = typecheck {
                                                let span = database_span(
                                                    diagnostic.location().span,
                                                    id.content(),
                                                    range,
                                                );
                                                result.diagnostics.push(SDiagnostic::new(
                                                    diagnostic
                                                        .with_file_path(path.clone())
                                                        .with_file_span(relative(span)),
                                                ));
                                            }
                                        }
                                    }

                                    if let Some(diagnostics) = reused {
                                        result.plpgsql_checked = true;
                                        result.diagnostics.extend(diagnostics);
                                    } else if plpgsql_check.enabled {
                                        let checked = pgls_plpgsql_check::check(
                                            pgls_plpgsql_check::PlPgSqlCheckParams {
                                                conn: &pool,
                                                sql: id.content(),
                                                ast: &ast,
                                                snapshot: snapshot.as_ref(),
                                                fatal_errors: plpgsql_check.fatal_errors,
                                                other_warnings: plpgsql_check.other_warnings,
                                                extra_warnings: plpgsql_check.extra_warnings,
                                                performance_warnings: plpgsql_check
                                                    .performance_warnings,
                                                security_warnings: plpgsql_check.security_warnings,
                                                compatibility_warnings: plpgsql_check
                                                    .compatibility_warnings,
                                                without_warnings: plpgsql_check.without_warnings,
                                                all_warnings: plpgsql_check.all_warnings,
                                                use_incomment_options: plpgsql_check
                                                    .use_incomment_options,
                                                incomment_options_usage_warning: plpgsql_check
                                                    .incomment_options_usage_warning,
                                                constant_tracing: plpgsql_check.constant_tracing,
                                            },
                                        )
                                        .await;
                                        let diagnostics = match checked {
                                            Ok(Some(diagnostics)) => {
                                                result.plpgsql_checked = true;
                                                diagnostics
                                            }
                                            Ok(None) => Vec::new(),
                                            Err(err) => {
                                                debug!("plpgsql_check failed: {err}");
                                                Vec::new()
                                            }
                                        };

                                        for diagnostic in diagnostics {
                                            let span =
                                                database_span(diagnostic.span, id.content(), range);
                                            result.diagnostics.push(SDiagnostic::new(
                                                diagnostic
                                                    .with_file_path(path.clone())
                                                    .with_file_span(relative(span)),
                                            ));
                                        }
                                    }

                                    Ok::<_, sqlx::Error>((id, range, result))
                                }
                            })
                            // In document order, for `DatabaseResults`.
                            .buffered(10)
                            .try_collect::<Vec<_>>()
                            .await
                    },
                    &stop,
                    should_stop,
                )?
                .map(|checked| (checked_with, checked))
                .map_err(WorkspaceError::from)
        });
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }

        match db_diagnostics {
            None => {
                doc.cache()
                    .set_database_results(DatabaseResults::default(), doc.generation());
                Ok(Some(DatabaseDiagnostics::default()))
            }
            Some(Ok((checked_with, checked))) => {
                // The diagnostics of this pull are the results it keeps, at the statements'
                // places.
                let mut results = DatabaseResults::new(checked);
                results.checked_with = Some(checked_with);
                let diagnostics = results.reuse(checked_statements());
                doc.cache().set_database_results(results, doc.generation());
                Ok(Some(diagnostics))
            }
            Some(Err(err @ WorkspaceError::DatabaseConnectionError(_))) => {
                // Database-backed diagnostics are best-effort. If the connection is
                // unreachable, keep publishing parser/static diagnostics instead of
                // failing the whole edit-triggered diagnostics request.
                debug!("Skipping database-backed diagnostics: {err}");
                doc.cache()
                    .set_database_results(DatabaseResults::default(), doc.generation());
                Ok(Some(DatabaseDiagnostics::default()))
            }
            Some(Err(err)) => Err(err),
        }
    }

    /// Check whether a file is a configuration file
    fn is_config_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|file_name| ConfigName::file_names().contains(&file_name))
    }
}

/// What the checks against the database need from the settings, see
/// [`WorkspaceServer::database_diagnostics`]. A pull copies it and releases the settings before it
/// checks: the lock of the settings is task-fair, so a settings update that waits for a pull
/// would hold up every request after it, edits included, until the database answers.
#[cfg(feature = "db")]
struct DatabaseCheckSettings {
    db: crate::settings::DatabaseSettings,
    typecheck: bool,
    plpgsql_check: crate::settings::PlPgSqlCheckSettings,
}

#[cfg(feature = "db")]
impl DatabaseCheckSettings {
    fn new(settings: &Settings) -> Self {
        Self {
            db: settings.db.clone(),
            typecheck: settings.typecheck.enabled,
            plpgsql_check: settings.plpgsql_check.clone(),
        }
    }
}

/// Check whether a file is a migration up to `migrations.after`. Both versions are read in the
/// format of the migration tool; an `after` that isn't one ignores nothing.
fn is_ignored_by_migration_settings(settings: &Settings, path: &Path) -> bool {
    settings
        .migrations
        .as_ref()
        .and_then(|migration_settings| {
            let migrations_dir = migration_settings.path.as_ref()?;
            let tool = migration_settings.tool;
            let after = tool.version(&migration_settings.after.as_ref()?.text())?;
            let version = tool.file(path, migrations_dir).version?;

            Some(version <= after)
        })
        .unwrap_or(false)
}

impl Workspace for WorkspaceServer {
    fn register_project_folder(
        &self,
        params: RegisterProjectFolderParams,
    ) -> Result<ProjectKey, WorkspaceError> {
        let path = params.path.unwrap_or_default();
        let mut workspace = self.workspaces_mut();
        let workspace = workspace.as_mut();
        let existing = workspace.get_project_key(&path);
        debug!("Register the project {:?}, known as {:?}", path, existing);

        let key = existing.unwrap_or_else(|| workspace.insert_project(path));
        workspace.set_real_path(key, params.real_path);
        Ok(key)
    }

    fn find_project(
        &self,
        params: FindProjectParams,
    ) -> Result<Option<ProjectKey>, WorkspaceError> {
        Ok(self
            .workspaces()
            .as_ref()
            .find_project(params.path.as_path()))
    }

    fn unregister_project_folder(
        &self,
        params: UnregisterProjectFolderParams,
    ) -> Result<(), WorkspaceError> {
        self.workspaces_mut()
            .as_mut()
            .remove_project(params.path.as_path());
        self.drop_unused_connections();
        Ok(())
    }

    /// Update the root settings of a project
    ///
    /// ## Panics
    /// This function may panic if the internal settings mutex has been poisoned
    /// by another thread having previously panicked while holding the lock
    #[tracing::instrument(level = "trace", skip(self), err)]
    fn update_settings(&self, params: UpdateSettingsParams) -> Result<(), WorkspaceError> {
        let mut workspace = self.workspaces_mut();
        let settings = workspace
            .as_mut()
            .get_settings_mut(params.project_key)
            .ok_or_else(WorkspaceError::no_project)?;

        if params.replace {
            // A configuration that can't be applied leaves the settings as they were.
            let mut replacement = Settings::default();
            replacement.merge_with_configuration(
                params.configuration,
                params.workspace_directory,
                params.vcs_base_path,
                params.gitignore_matches.as_slice(),
            )?;
            *settings = replacement;
        } else {
            settings.merge_with_configuration(
                params.configuration,
                params.workspace_directory,
                params.vcs_base_path,
                params.gitignore_matches.as_slice(),
            )?;
        }
        drop(workspace);
        self.drop_unused_connections();

        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self), err)]
    fn update_nested_settings(
        &self,
        params: UpdateNestedSettingsParams,
    ) -> Result<UpdateNestedSettingsResult, WorkspaceError> {
        let mut entries = params.nested;
        // The settings above a folder decide whether it is ignored, so start with the shallowest.
        entries.sort_by(|a, b| {
            (a.directory.components().count(), &a.directory)
                .cmp(&(b.directory.components().count(), &b.directory))
        });

        let mut result = UpdateNestedSettingsResult::default();
        let mut nested: Vec<(PathBuf, Settings)> = Vec::new();
        {
            let workspace = self.workspaces();
            let workspace = workspace.as_ref();
            let project_path = workspace
                .get_project_path(params.project_key)
                .ok_or_else(WorkspaceError::no_project)?;
            let root = workspace
                .get_settings(params.project_key)
                .ok_or_else(WorkspaceError::no_project)?;

            for entry in entries {
                let directory = entry.directory;
                if directory == project_path.as_path()
                    || !directory.starts_with(project_path.as_path())
                    || nested.iter().any(|(applied, _)| applied == &directory)
                {
                    continue;
                }
                let above = nested
                    .iter()
                    .rev()
                    .find(|(applied, _)| directory.starts_with(applied))
                    .map_or(root, |(_, settings)| settings);
                if above.files.is_ignored(&directory) {
                    continue;
                }

                // A configuration that cannot be applied falls back to the defaults rather than to
                // the settings above it, which could point at another database.
                let mut settings = Settings::default();
                if let Err(error) = settings.merge_with_configuration(
                    entry.configuration,
                    Some(directory.clone()),
                    entry.vcs_base_path,
                    entry.gitignore_matches.as_slice(),
                ) {
                    result.errors.push(NestedSettingsError {
                        directory: directory.clone(),
                        message: error.to_string(),
                    });
                    settings = Settings::default();
                }
                result.applied.push(directory.clone());
                nested.push((directory, settings));
            }
        }

        self.workspaces_mut()
            .as_mut()
            .set_nested_settings(params.project_key, nested);
        self.drop_unused_connections();
        Ok(result)
    }

    /// Add a new file to the workspace
    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "info", skip_all, fields(path = params.path.as_path().as_os_str().to_str()), err)]
    fn open_file(&self, params: OpenFileParams) -> Result<(), WorkspaceError> {
        let (settings_version, migration_tool, template, max_size) =
            self.file_settings(params.project_key, &params.path);
        let mut documents = self.documents.write();
        // A client that opens the file again without closing it sends its current text, which
        // replaces the document and its caches like a close and an open.
        documents.insert(
            params.path.clone(),
            Arc::new(Document::open(
                params.project_key,
                settings_version,
                migration_tool,
                template,
                max_size,
                params.content,
                params.version,
            )),
        );
        self.document_caches.remove(&params.path);

        Ok(())
    }

    /// Remove a file from the workspace
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn close_file(&self, params: super::CloseFileParams) -> Result<(), WorkspaceError> {
        let mut documents = self.documents.write();
        documents
            .remove(&params.path)
            .ok_or_else(WorkspaceError::not_found)?;
        self.document_caches.remove(&params.path);

        Ok(())
    }

    /// Change the content of an open file
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        version = params.version
    ), err)]
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn change_file(&self, params: super::ChangeFileParams) -> Result<(), WorkspaceError> {
        // Read before locking the documents, see `refresh_migration_tool`.
        let (settings_version, migration_tool, template, max_size) =
            self.file_settings(params.project_key, &params.path);
        let mut documents = self.documents.write();

        let (stale_tool, stale) = match documents.entry(params.path.clone()) {
            // A request that still works on the previous version keeps it. The copy shares the
            // document's cache.
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let doc = Arc::make_mut(entry.get_mut());
                let stale_tool = (!doc.has_migration_tool_of(params.project_key, settings_version))
                    .then(|| {
                        doc.set_settings(
                            params.project_key,
                            settings_version,
                            migration_tool,
                            template,
                            max_size,
                        )
                    });
                (
                    stale_tool,
                    doc.update_content(params.content, params.version),
                )
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Arc::new(Document::open(
                    params.project_key,
                    settings_version,
                    migration_tool,
                    template,
                    max_size,
                    params.content,
                    params.version,
                )));
                return Ok(());
            }
        };
        drop(documents);
        if let Some(stale_tool) = stale_tool {
            stale_tool.drop_in_background();
        }
        stale.drop_in_background();

        Ok(())
    }

    fn server_info(&self) -> Option<&ServerInfo> {
        None
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn get_file_content(&self, params: GetFileContentParams) -> Result<String, WorkspaceError> {
        let document = self.document(&params.path)?;
        Ok(document.get_document_content().to_string())
    }

    fn is_path_ignored(&self, params: IsPathIgnoredParams) -> Result<bool, WorkspaceError> {
        Ok(self.is_ignored(params.project_key, params.pgls_path.as_path()))
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_code_actions(
        &self,
        params: CodeActionsParams,
    ) -> Result<CodeActionsResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let settings = self.workspaces();
        let settings = settings.settings_for(params.project_key, params.path.as_path());

        let disabled_reason = match settings.as_deref() {
            Some(settings) => settings.db.statement_execution_disabled_reason(),
            None => Some("Statement execution not allowed against database.".into()),
        };

        let mut actions = Vec::new();
        if let Some(settings) = &settings {
            // Editors request code actions whenever the cursor moves. Without a rule selection,
            // this is the analysis that the diagnostics of the last edit cached.
            let should_stop = self.should_stop(&params.path, doc);
            if let Some(analysis) = self.analyse_document(
                params.project_key,
                settings,
                &params.path,
                doc,
                AnalysisRequest::all(&params.only, &params.skip, &should_stop),
            ) {
                // Only the diagnostics at the cursor, before the suppressions look at them.
                let suppressions = doc.suppressions();
                actions.extend(code_actions::lint::lint_actions(
                    analysis
                        .lint_diagnostics()
                        .iter()
                        .filter(|diagnostic| {
                            diagnostic
                                .location()
                                .span
                                .is_some_and(|span| span.contains_inclusive(params.cursor_position))
                        })
                        .filter(|diagnostic| !suppressions.is_suppressed(*diagnostic)),
                    doc,
                    params.cursor_position,
                ));
            }
        }
        actions.extend(self.refactor_code_actions(
            params.project_key,
            &params.path,
            settings.as_deref(),
            doc,
            params.cursor_position,
        ));
        actions.extend(code_actions::execute_statement::execute_statement_actions(
            doc,
            params.cursor_position,
            disabled_reason,
        ));

        #[cfg(feature = "db")]
        let invalidate_disabled_reason = match settings {
            Some(settings)
                if self
                    .connection
                    .with_pool(&settings.db, |_| Ok::<(), WorkspaceError>(()))
                    .is_some() =>
            {
                None
            }
            _ => Some("No database connection available.".into()),
        };

        #[cfg(not(feature = "db"))]
        let invalidate_disabled_reason: Option<String> =
            Some("Database support not enabled.".into());

        actions.push(code_actions::schema_cache::invalidate_schema_cache_action(
            invalidate_disabled_reason,
        ));

        self.charge_document_caches(&params.path, doc);
        Ok(CodeActionsResult { actions })
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn fix_file(&self, params: FixFileParams) -> Result<FixFileResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let code = document.get_document_content().to_string();

        let settings = self.workspaces();
        let Some(settings) = settings.settings_for(params.project_key, params.path.as_path())
        else {
            return Ok(FixFileResult {
                code,
                fixes_applied: 0,
                skipped_suggested_fixes: 0,
            });
        };

        Ok(code_actions::lint::fix_file(
            &params.path,
            &document,
            code,
            params.fix_file_mode,
            |doc| {
                self.lint_diagnostics(
                    params.project_key,
                    &settings,
                    &params.path,
                    doc,
                    &params.only,
                    &params.skip,
                )
            },
        ))
    }

    #[cfg(feature = "db")]
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn execute_statement(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<ExecuteStatementResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let stmt = doc.statement(&params.statement_id).map(|stmt| {
            let ast = doc.parse(&stmt).as_ref().as_ref().ok().cloned();
            (stmt.range(), doc.sql(&stmt).to_owned(), ast)
        });
        // Finding the statement parsed it, or the statement it is embedded in.
        self.charge_document_caches(&params.path, doc);
        // The content is the analysed text, which is the statement as written outside of the
        // parts that the migration tool replaces. With such parts, neither is what it runs.
        let touches_placeholder = stmt
            .as_ref()
            .is_some_and(|(range, _, _)| doc.touches_placeholder(*range));
        // Files can change while the statement runs, so don't keep the version it is in.
        drop(document);
        let Some((range, content, ast)) = stmt else {
            return Ok(ExecuteStatementResult {
                message: "Statement was not found in document.".into(),
                ..Default::default()
            });
        };

        let Some(ast) = ast else {
            return Ok(ExecuteStatementResult {
                message: "Statement is invalid.".into(),
                ..Default::default()
            });
        };

        if touches_placeholder {
            return Ok(ExecuteStatementResult {
                message: code_actions::execute_statement::PLACEHOLDER_EXECUTION_DISABLED.into(),
                ..Default::default()
            });
        }

        if let Some(message) = execution::refusal(&ast) {
            return Ok(ExecuteStatementResult {
                message,
                ..Default::default()
            });
        }

        let settings = self.workspaces();
        let no_connection = ExecuteStatementResult {
            message: "No database connection available.".into(),
            ..Default::default()
        };
        let Some(db) = settings
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.db.clone())
        else {
            return Ok(no_connection);
        };
        // The settings can change while the statement runs.
        drop(settings);

        if let Some(reason) = db.statement_execution_disabled_reason() {
            return Ok(ExecuteStatementResult {
                message: reason,
                ..Default::default()
            });
        }

        let options = execution::ExecuteOptions {
            is_query: execution::is_query(&ast),
            timeout: db.statement_timeout,
        };
        let Some((_running, cancelled)) = self.running_statements.start(&params) else {
            return Ok(ExecuteStatementResult {
                message: format!(
                    "{RUNNING_STATEMENTS_MAX} statements are already running. Wait for one to finish, or cancel it."
                ),
                ..Default::default()
            });
        };

        let result = self.connection.with_pools(&db, |pools| {
            let statement_pools = pools.clone();
            let result = self
                .runtime
                .run(async move {
                    execution::execute_statement(&statement_pools, &content, options, cancelled)
                        .await
                })?
                .map_err(WorkspaceError::from)?;

            // Diagnostics, completions and hover should see the objects the statement created.
            if result.error.is_none() && execution::may_change_schema(&ast) {
                self.snapshot.clear_connection(&pools.pool);
            }
            Ok(result)
        });

        let Some(result) = result else {
            return Ok(no_connection);
        };

        let mut result = result?;
        if let Some(position) = result
            .error
            .as_mut()
            .and_then(|error| error.position.as_mut())
        {
            *position += range.start();
        }
        Ok(result)
    }

    #[cfg(not(feature = "db"))]
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn execute_statement(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<ExecuteStatementResult, WorkspaceError> {
        Ok(ExecuteStatementResult {
            message: "Statement execution requires database support.".into(),
            ..Default::default()
        })
    }

    #[cfg(feature = "db")]
    fn cancel_statement_execution(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<(), WorkspaceError> {
        self.running_statements.cancel(&params);
        Ok(())
    }

    #[cfg(not(feature = "db"))]
    fn cancel_statement_execution(
        &self,
        _params: ExecuteStatementParams,
    ) -> Result<(), WorkspaceError> {
        Ok(())
    }

    #[cfg(feature = "db")]
    fn invalidate_schema_cache(
        &self,
        params: InvalidateSchemaCacheParams,
    ) -> Result<(), WorkspaceError> {
        if params.scope == SchemaCacheScope::All {
            // Clear all schemas - both db-loaded and json-loaded
            // DB completions always take precedence when a connection is available,
            // so clearing the json schema keeps behavior consistent
            self.snapshot.clear_all();
        } else {
            // Every project can have its own database, so clear the schemas of all connections
            self.snapshot.clear_all_connections();
        }
        Ok(())
    }

    #[cfg(not(feature = "db"))]
    fn invalidate_schema_cache(
        &self,
        _params: InvalidateSchemaCacheParams,
    ) -> Result<(), WorkspaceError> {
        self.snapshot.clear_all();
        Ok(())
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_file_diagnostics(
        &self,
        params: PullFileDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let workspaces = self.workspaces();

        let settings = match workspaces.settings_for(params.project_key, params.path.as_path()) {
            Some(settings) => settings,
            None => {
                // return an empty result if no settings are available
                // we might want to return an error here in the future
                return Ok(PullDiagnosticsResult::default());
            }
        };

        let document = self.document(&params.path)?;

        let doc = &*document;

        /*
         * The statements in the document might already have associated diagnostics,
         * e.g. if they contain syntax errors that surfaced while parsing/splitting the statements
         */
        let mut diagnostics: Vec<SDiagnostic> = doc.document_diagnostics().to_vec();
        let path = params.path.as_path().display().to_string();

        diagnostics.extend(
            doc.migration_script()
                .marker_diagnostics(doc.statement_ranges())
                .into_iter()
                .map(|diagnostic| SDiagnostic::new(Error::from(diagnostic).with_file_path(&path))),
        );
        if self.file_kind(&settings, &params.path) == FileKind::Migration {
            diagnostics.extend(
                doc.psql_diagnostics().into_iter().map(|diagnostic| {
                    SDiagnostic::new(Error::from(diagnostic).with_file_path(&path))
                }),
            );
        }

        let should_stop = self.should_stop(&params.path, doc);
        let Some(analysis) = self.analyse_document(
            params.project_key,
            &settings,
            &params.path,
            doc,
            AnalysisRequest {
                categories: params.categories,
                only: &params.only,
                skip: &params.skip,
                should_stop: &should_stop,
            },
        ) else {
            // The document changed or the request was cancelled. The diagnostics would be
            // outdated anyway.
            return Ok(PullDiagnosticsResult::outdated(
                self.document(&params.path).ok().map(|doc| doc.version()),
            ));
        };

        let lint_diagnostics: Vec<SDiagnostic> = analysis
            .lint_diagnostics()
            .iter()
            .cloned()
            .map(Error::from)
            .map(|d| {
                let severity = d
                    .category()
                    .and_then(|category| settings.get_severity_from_rule_code(category))
                    .unwrap_or(Severity::Warning);

                let span = d.location().span;
                SDiagnostic::new(
                    d.with_file_path(path.clone())
                        .with_file_span(span)
                        .with_severity(severity),
                )
            })
            .collect();

        // The checks against the database wait for it, seconds on long files, so they don't hold
        // the settings, see `DatabaseCheckSettings`.
        #[cfg(feature = "db")]
        let database_settings = DatabaseCheckSettings::new(&settings);
        drop(workspaces);

        /*
         * Checks against the database: statements that reference only objects that exist
         * unchanged in the database are typechecked with EXPLAIN, and PL/pgSQL functions with
         * plpgsql_check.
         */
        #[cfg(feature = "db")]
        let (plpgsql_checked, pending_diagnostics) = {
            let Some(database) = self.database_diagnostics(
                &database_settings,
                &params.path,
                doc,
                &analysis,
                params.database_checks,
                &should_stop,
            )?
            else {
                // The document changed or the request was cancelled.
                return Ok(PullDiagnosticsResult::outdated(
                    self.document(&params.path).ok().map(|doc| doc.version()),
                ));
            };
            // A statement that the checks haven't checked since an edit may still need its
            // suppressions of them.
            let pending = database.pending();
            diagnostics.extend(database.diagnostics);
            (database.plpgsql_checked, pending)
        };
        #[cfg(not(feature = "db"))]
        let (plpgsql_checked, pending_diagnostics): (
            Vec<TextRange>,
            Vec<PendingDiagnostic>,
        ) = (Vec::new(), Vec::new());

        // Ignore a syntax error if we already have more specialized diagnostics for the same
        // statement, e.g. from plpgsql_check for CREATE FUNCTION statements. The spans are sorted
        // by their start, so that each syntax error only looks at the diagnostics that start in
        // it. The syntax errors are of different statements and don't overlap, so the ones added
        // below don't cover each other.
        let mut covering: Vec<TextRange> = diagnostics
            .iter()
            .filter_map(|d| d.location().span)
            .collect();
        covering.sort_unstable_by_key(|span| (span.start(), span.end()));
        // The PL/pgSQL functions that plpgsql_check checked, which don't overlap.
        let mut plpgsql_checked = plpgsql_checked;
        plpgsql_checked.sort_unstable_by_key(|range| range.start());
        for diagnostic in analysis.syntax_diagnostics() {
            let covered = diagnostic.location().span.is_some_and(|syntax_span| {
                let first = covering.partition_point(|span| span.start() < syntax_span.start());
                covering
                    .get(first..)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|span| span.start() <= syntax_span.end())
                    .any(|span| span.end() <= syntax_span.end())
            });
            // plpgsql_check compiles the function with the PL/pgSQL compiler and locates its
            // syntax errors, while the error of libpg_query spans the whole function body. Only
            // the last function that starts before the error can contain it.
            let checked = diagnostic.location().span.is_some_and(|syntax_span| {
                plpgsql_checked
                    .partition_point(|range| range.start() <= syntax_span.start())
                    .checked_sub(1)
                    .and_then(|last| plpgsql_checked.get(last))
                    .is_some_and(|range| range.contains_range(syntax_span))
            });
            if !covered && !checked {
                diagnostics.push(SDiagnostic::new(
                    diagnostic
                        .clone()
                        .with_file_path(path.clone())
                        .with_severity(Severity::Error),
                ));
            }
        }

        diagnostics.extend(lint_diagnostics);

        let suppressions = doc.suppressions();

        let disabled_suppression_errors =
            suppressions.get_disabled_diagnostic_suppressions_as_errors(analysis.disabled_rules());

        let mut unused_suppression_errors =
            suppressions.get_unused_suppressions_as_errors(&diagnostics, &pending_diagnostics);
        unused_suppression_errors.retain(|error| !analysis.is_skipped(error.span.start()));

        let suppression_errors: Vec<Error> = suppressions
            .diagnostics
            .iter()
            .chain(disabled_suppression_errors.iter())
            .chain(unused_suppression_errors.iter())
            .cloned()
            .map(Error::from)
            .collect::<Vec<pgls_diagnostics::Error>>();

        diagnostics.retain(|d| !suppressions.is_suppressed(d));
        diagnostics.extend(suppression_errors.into_iter().map(SDiagnostic::new));

        self.charge_document_caches(&params.path, doc);
        info!("Pulled {:?} diagnostic(s)", diagnostics.len());
        Ok(PullDiagnosticsResult {
            version: Some(doc.version()),
            ..PullDiagnosticsResult::limited(diagnostics, params.max_diagnostics)
        })
    }

    #[cfg(feature = "db")]
    fn pull_db_diagnostics(
        &self,
        params: crate::features::diagnostics::PullDatabaseDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        let settings = self.workspaces();
        let Some(settings) = settings.settings(params.project_key) else {
            debug!("No settings available. Returning empty diagnostics.");
            return Ok(PullDiagnosticsResult::default());
        };

        let splinter_enabled = settings.splinter.enabled;
        let pglinter_enabled = settings.pglinter.enabled;
        if !splinter_enabled && !pglinter_enabled {
            debug!("Splinter and pglinter are disabled. Skipping database linting.");
            return Ok(PullDiagnosticsResult::default());
        }

        // A filter per tool, each from its own registry and configuration.
        let (splinter_enabled_rules, splinter_disabled_rules) =
            AnalyserVisitorBuilder::new(settings)
                .with_splinter_rules(&params.only, &params.skip)
                .finish();
        let (pglinter_enabled_rules, pglinter_disabled_rules) =
            AnalyserVisitorBuilder::new(settings)
                .with_pglinter_rules(&params.only, &params.skip)
                .finish();

        let categories = params.categories;
        let splinter_config = settings.splinter.to_configuration();
        let Some(database_diagnostics) = self.connection.with_pool(&settings.db, |pool| {
            let snapshot = match self.snapshot.load(pool) {
                Ok(snapshot) => Some(snapshot),
                Err(err @ WorkspaceError::DatabaseConnectionError(_)) => return Err(err),
                Err(err) => {
                    debug!("Unable to load the database snapshot for database linting: {err}");
                    None
                }
            };

            let pool = pool.clone();
            let result = self.runtime.run(async move {
                let mut splinter_diagnostics = Vec::new();
                if splinter_enabled {
                    let filter = AnalysisFilter {
                        categories,
                        enabled_rules: Some(splinter_enabled_rules.as_slice()),
                        disabled_rules: &splinter_disabled_rules,
                    };
                    let splinter_params = pgls_splinter::SplinterParams {
                        conn: &pool,
                        snapshot: snapshot.as_deref(),
                        config: Some(&splinter_config),
                    };
                    splinter_diagnostics =
                        pgls_splinter::run_splinter(splinter_params, &filter).await?;
                }

                let mut pglinter_diagnostics = Vec::new();
                match snapshot.as_deref() {
                    Some(snapshot) if pglinter_enabled => {
                        let filter = AnalysisFilter {
                            categories,
                            enabled_rules: Some(pglinter_enabled_rules.as_slice()),
                            disabled_rules: &pglinter_disabled_rules,
                        };
                        let pglinter_params = pgls_pglinter::PglinterParams {
                            conn: &pool,
                            snapshot,
                        };
                        // Each run reads the rules and the messages of the extension again, so
                        // that changes to them show on the next run.
                        pglinter_diagnostics =
                            pgls_pglinter::run_pglinter(pglinter_params, &filter).await?;
                    }
                    None if pglinter_enabled => {
                        debug!("pglinter needs the database snapshot. Skipping pglinter checks.");
                    }
                    _ => {}
                }

                Ok::<_, sqlx::Error>((splinter_diagnostics, pglinter_diagnostics))
            })?;

            result.map_err(WorkspaceError::from)
        }) else {
            debug!("No database connection available. Skipping database linting.");
            return Ok(PullDiagnosticsResult::default());
        };
        let (splinter_diagnostics, pglinter_diagnostics) = database_diagnostics?;

        Ok(PullDiagnosticsResult::limited(
            splinter_diagnostics
                .into_iter()
                .map(SDiagnostic::new)
                .chain(pglinter_diagnostics.into_iter().map(SDiagnostic::new))
                .collect(),
            params.max_diagnostics,
        ))
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_file_formatting(
        &self,
        params: PullFileFormattingParams,
    ) -> Result<PullFormattingResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let settings = self.workspaces();

        let settings = match settings.settings_for(params.project_key, params.path.as_path()) {
            Some(settings) => settings,
            None => {
                return Ok(PullFormattingResult::default());
            }
        };

        if !settings.formatter.is_formatted(settings.path()) {
            return Ok(PullFormattingResult::default());
        }

        let document = self.document(&params.path)?;

        let doc = &*document;

        let should_stop = self.should_stop(&params.path, doc);
        let result = formatting::format_document(
            doc,
            &settings.formatter,
            params.range,
            &params.path.as_path().display().to_string(),
            &should_stop,
        );
        self.charge_document_caches(&params.path, doc);
        // The document changed or the request was cancelled, so the result would be discarded.
        // An empty result has no edits.
        Ok(result.unwrap_or_default())
    }

    #[cfg(feature = "db")]
    fn check_database_connection(
        &self,
        params: CheckDatabaseConnectionParams,
    ) -> Result<CheckDatabaseConnectionResult, WorkspaceError> {
        // Every configuration file of the project can have its own database, so check each of
        // them once, with the folders that use it.
        let mut connections: Vec<(DatabaseSettings, Vec<PathBuf>)> = Vec::new();
        let mut errors = Vec::new();
        for (folder, settings) in self
            .workspaces()
            .as_ref()
            .get_all_settings(params.project_key)
        {
            // An invalid connection string disables the connection, so say why.
            if let Some(error) = &settings.db.connection_string_error {
                if !errors.contains(error) {
                    errors.push(error.clone());
                }
                continue;
            }
            if !settings.db.enable_connection {
                continue;
            }
            let existing = connections.iter_mut().find(|(db, _)| {
                ConnectionKey::from(db) == ConnectionKey::from(&settings.db)
                    && db.connection_string == settings.db.connection_string
                    && db.password == settings.db.password
                    && db.conn_timeout_secs == settings.db.conn_timeout_secs
            });
            match existing {
                Some((_, folders)) => folders.push(folder.to_path_buf()),
                None => connections.push((settings.db.clone(), vec![folder.to_path_buf()])),
            }
        }

        // Concurrently, so that unreachable databases time out together rather than one after
        // the other.
        let results: Vec<_> = std::thread::scope(|scope| {
            let checks: Vec<_> = connections
                .iter()
                .map(|(db, _)| {
                    scope.spawn(|| {
                        self.connection
                            .try_with_pool(db, |pool| self.snapshot.load(pool).map(|_| ()))
                    })
                })
                .collect();
            checks
                .into_iter()
                .map(|check| {
                    check.join().unwrap_or_else(|_| {
                        Some(Err(WorkspaceError::runtime("A connection check panicked.")))
                    })
                })
                .collect()
        });

        for ((db, folders), result) in connections.iter().zip(results) {
            match result {
                None | Some(Ok(())) => {}
                Some(Err(err @ WorkspaceError::DatabaseConnectionError(_))) => {
                    let folders: Vec<_> = folders
                        .iter()
                        .filter(|folder| !folder.as_os_str().is_empty())
                        .map(|folder| folder.display().to_string())
                        .collect();
                    let used_by = if folders.is_empty() {
                        String::new()
                    } else {
                        format!(", the database of {}", folders.join(", "))
                    };
                    errors.push(format!(
                        "Could not connect to {}@{}:{}/{}{used_by}: {err}",
                        db.username, db.host, db.port, db.database
                    ));
                }
                Some(Err(err)) => return Err(err),
            }
        }
        Ok(CheckDatabaseConnectionResult { errors })
    }

    #[cfg(not(feature = "db"))]
    fn check_database_connection(
        &self,
        _params: CheckDatabaseConnectionParams,
    ) -> Result<CheckDatabaseConnectionResult, WorkspaceError> {
        Ok(CheckDatabaseConnectionResult::default())
    }

    #[cfg(not(feature = "db"))]
    fn pull_db_diagnostics(
        &self,
        _params: crate::features::diagnostics::PullDatabaseDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        debug!("Database diagnostics require database support.");
        Ok(PullDiagnosticsResult::default())
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn get_completions(
        &self,
        params: GetCompletionsParams,
    ) -> Result<CompletionsResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let settings = self.workspaces();
        let settings = settings
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        #[cfg(feature = "db")]
        let Some(snapshot) = settings
            .and_then(|settings| {
                self.connection
                    .with_pool(&settings.db, |pool| self.snapshot.load(pool))
            })
            .transpose()?
        else {
            tracing::debug!("No database connection available. Skipping completions.");
            return Ok(CompletionsResult::default());
        };

        #[cfg(not(feature = "db"))]
        let Some(snapshot) = self.snapshot.get() else {
            tracing::debug!("No schema loaded. Skipping completions.");
            return Ok(CompletionsResult::default());
        };

        match get_statement_for_completions(doc, params.position) {
            None => {
                tracing::debug!("No statement found.");
                Ok(CompletionsResult::default())
            }
            Some((stmt, cst)) => {
                let position = stmt.statement_offset(params.position);
                let request =
                    self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
                let (snapshot, catalog) = self.catalog_before(&request, doc, &stmt);
                let search_path = settings
                    .map(|settings| settings.typecheck.search_path.as_slice())
                    .unwrap_or_default();
                let function = doc.function(stmt.id());

                let items = pgls_completions::complete(pgls_completions::CompletionParams {
                    position,
                    schema: snapshot.as_ref(),
                    catalog: catalog.as_deref(),
                    search_path,
                    tree: &cst,
                    text: doc.sql(&stmt).to_string(),
                    function: function.as_ref(),
                });

                self.charge_document_caches(&params.path, doc);
                Ok(CompletionsResult::in_document(items, &stmt))
            }
        }
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn on_hover(&self, params: OnHoverParams) -> Result<OnHoverResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let settings = self.workspaces();
        let settings = settings
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        #[cfg(feature = "db")]
        let Some(snapshot) = settings
            .and_then(|settings| {
                self.connection
                    .with_pool(&settings.db, |pool| self.snapshot.load(pool))
            })
            .transpose()?
        else {
            tracing::debug!("No database connection available. Skipping hover.");
            return Ok(OnHoverResult::default());
        };

        #[cfg(not(feature = "db"))]
        let Some(snapshot) = self.snapshot.get() else {
            tracing::debug!("No schema loaded. Skipping hover.");
            return Ok(OnHoverResult::default());
        };

        // The innermost statement: the body of a SQL function rather than its `CREATE FUNCTION`.
        match doc.statements_at(params.position).last() {
            Some(stmt) => {
                let ts_tree = doc.tree(&stmt);
                let position_in_stmt = stmt.statement_offset(params.position);
                let request =
                    self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
                let (references, snapshot) =
                    self.hover_references(&request, doc, &stmt, params.position);

                let markdown_blocks = pgls_hover::on_hover(pgls_hover::OnHoverParams {
                    ts_tree: &ts_tree,
                    snapshot: &snapshot,
                    position: position_in_stmt,
                    stmt_sql: doc.sql(&stmt),
                    references: &references,
                })
                .unwrap_or_default();

                self.charge_document_caches(&params.path, doc);
                Ok(OnHoverResult { markdown_blocks })
            }
            None => Ok(OnHoverResult::default()),
        }
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        range = ?params.range
    ), err)]
    fn pull_inlay_hints(
        &self,
        params: PullInlayHintsParams,
    ) -> Result<PullInlayHintsResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let settings = self.workspaces();
        let settings = settings
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());
        let parameter_names = match settings.map_or(Some(ParameterNameHints::All), |settings| {
            settings
                .inlay_hints
                .enabled
                .then_some(settings.inlay_hints.parameter_names)
        }) {
            Some(ParameterNameHints::All) => pgls_inlay_hints::ParameterNameHints::All,
            Some(ParameterNameHints::Literals) => pgls_inlay_hints::ParameterNameHints::Literals,
            Some(ParameterNameHints::None) | None => return Ok(PullInlayHintsResult::default()),
        };

        // During the reconnect backoff this returns the connection error too, so that the client
        // is asked to request them again once the database is reachable.
        #[cfg(feature = "db")]
        let Some(snapshot) = settings
            .and_then(|settings| {
                self.connection
                    .try_with_pool(&settings.db, |pool| self.snapshot.load(pool))
            })
            .transpose()?
        else {
            tracing::debug!("No database connection available. Skipping inlay hints.");
            return Ok(PullInlayHintsResult::default());
        };

        #[cfg(not(feature = "db"))]
        let Some(snapshot) = self.snapshot.get() else {
            tracing::debug!("No schema loaded. Skipping inlay hints.");
            return Ok(PullInlayHintsResult::default());
        };

        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let mut hints = Vec::new();
        for statements in self.resolved_statements(&request, doc, params.range) {
            for resolved in statements.iter() {
                let stmt = &resolved.stmt;
                let Some(sql) = stmt.sql.as_deref() else {
                    continue;
                };
                if stmt.range.intersect(params.range).is_none() {
                    continue;
                }
                hints.extend(
                    pgls_inlay_hints::inlay_hints_of_references(
                        &resolved.references,
                        sql,
                        parameter_names,
                    )
                    .into_iter()
                    .map(|hint| InlayHint {
                        offset: stmt.document_offset(hint.offset),
                        label: hint.label,
                        kind: hint.kind.into(),
                    }),
                );
            }
        }

        hints.sort_by_key(|hint| hint.offset);
        self.charge_document_caches(&params.path, doc);
        Ok(PullInlayHintsResult { hints })
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        range = ?params.range
    ), err)]
    fn pull_semantic_tokens(
        &self,
        params: PullSemanticTokensParams,
    ) -> Result<PullSemanticTokensResult, WorkspaceError> {
        self.refresh_migration_tool(params.project_key, &params.path);
        let document = self.document(&params.path)?;
        let doc = &*document;

        let settings = self.workspaces();
        let settings = settings
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());
        if !settings.is_none_or(|settings| settings.semantic_tokens.enabled) {
            return Ok(PullSemanticTokensResult::default());
        }

        // During the reconnect backoff this returns the connection error too, so that the client
        // is asked to request them again once the database is reachable.
        #[cfg(feature = "db")]
        let Some(snapshot) = settings
            .and_then(|settings| {
                self.connection
                    .try_with_pool(&settings.db, |pool| self.snapshot.load(pool))
            })
            .transpose()?
        else {
            tracing::debug!("No database connection available. Skipping semantic tokens.");
            return Ok(PullSemanticTokensResult::default());
        };

        #[cfg(not(feature = "db"))]
        let Some(snapshot) = self.snapshot.get() else {
            tracing::debug!("No schema loaded. Skipping semantic tokens.");
            return Ok(PullSemanticTokensResult::default());
        };

        let range = params
            .range
            .unwrap_or_else(|| TextRange::up_to(TextSize::of(doc.get_document_content())));
        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let mut tokens = Vec::new();
        for statements in self.resolved_statements(&request, doc, range) {
            for resolved in statements.iter() {
                let stmt = &resolved.stmt;
                let Some(sql) = stmt.sql.as_deref() else {
                    continue;
                };
                if stmt.range.intersect(range).is_none() {
                    continue;
                }
                tokens.extend(
                    pgls_semantic_tokens::semantic_tokens_of_references(&resolved.references, sql)
                        .into_iter()
                        .map(|token| SemanticToken {
                            range: stmt.document_range(token.range),
                            kind: token.kind.into(),
                            default_library: token.default_library,
                        }),
                );
            }
        }

        // The body of a SQL function is a statement of its own, inside its `CREATE FUNCTION`.
        tokens.sort_by_key(|token| (token.range.start(), token.range.end()));
        let mut end = TextSize::default();
        tokens.retain(|token| {
            let keep = token.range.start() >= end;
            if keep {
                end = token.range.end();
            }
            keep
        });
        self.charge_document_caches(&params.path, doc);
        Ok(PullSemanticTokensResult { tokens })
    }
}

/// Moves the span of a diagnostic from the database, which is relative to the text of the
/// statement at `range`, into the file. The span is computed from positions that the database
/// reports, so it may not fit the statement as we have it, e.g. after the file changed. A span
/// that isn't inside the statement or not on char boundaries of its text becomes the statement.
#[cfg(feature = "db")]
fn database_span(span: Option<TextRange>, statement: &str, range: TextRange) -> TextRange {
    span.filter(|span| {
        span.end() <= range.len()
            && statement
                .get(std::ops::Range::<usize>::from(*span))
                .is_some()
    })
    .map_or(range, |span| span + range.start())
}

// Two attributes, because clippy only exempts tests from the panic lints under a plain `cfg(test)`.
#[cfg(test)]
#[cfg(feature = "db")]
mod tests;
