//! The walk over the statements of a document for the editor features: hover, completions,
//! inlay hints, semantic tokens and the expand-`*` action.
//!
//! It is lint's walk, [`pgls_walk::walk_statements`], resumed from the checkpoints that the
//! document keeps, and what it resolves is kept for the next requests, see
//! [`super::document_cache::WalkCache`]. A request that only needs what is cached doesn't walk.

use std::sync::Arc;

use pgls_catalog::{Catalog, CatalogBase, Origin, Snapshot};
use pgls_fs::PgLSPath;
use pgls_resolve::{ColumnSource, FunctionContext, PlpgsqlSymbol, Reference};
use pgls_text_size::{TextRange, TextSize};
use pgls_walk::{
    AnalysableStatement, AnalysedFileContext, CollectReferences, ResolveOptions,
    STOP_CHECK_INTERVAL, Unit, WalkParams,
};

use super::{
    WorkspaceServer,
    document::{Document, DocumentStatement, StatementWalkInput},
    document_cache::{CacheKey, MigrationContext, ResolvedStatement, WalkCache},
};
use crate::settings::Settings;

/// What an editor request on a document walks with.
pub(super) struct EditorRequest<'a> {
    /// The path of the document, to check whether it changed while the request runs.
    pub(super) path: &'a PgLSPath,
    /// The settings of the document.
    pub(super) settings: Option<&'a Settings>,
    /// The database snapshot the catalog starts from.
    pub(super) snapshot: Arc<Snapshot>,
    pub(super) key: CacheKey,
    /// The migration sections of the document.
    sections: Vec<Unit>,
    context: MigrationContext,
}

/// A variable, parameter or label of a PL/pgSQL function and its uses, see
/// [`WorkspaceServer::plpgsql_symbol_at`].
pub(super) struct PlpgsqlSymbolUses {
    /// Where it is declared in the document, if it was found.
    pub(super) declaration: Option<TextRange>,
    /// Where the statements and expressions of the function reference it in the document, in
    /// order.
    pub(super) references: Vec<TextRange>,
}

/// What hover at a position looks at, see [`WorkspaceServer::hover_references`].
pub(super) struct HoverReferences {
    /// The statement to hover in.
    pub(super) stmt: DocumentStatement,
    /// The references of the statement whose span contains the position.
    pub(super) references: Vec<Reference>,
    /// The database snapshot as the statement sees it.
    pub(super) snapshot: Arc<Snapshot>,
    /// The function whose parameters and variables the references can be.
    pub(super) function: Option<FunctionContext>,
}

impl EditorRequest<'_> {
    /// Runs `f` on what the walks over `doc` left for this request, see
    /// [`super::document_cache::DocumentCache::with_walk`].
    fn with_walk<R>(&self, doc: &Document, f: impl FnOnce(&mut WalkCache) -> R) -> R {
        doc.cache()
            .with_walk(&self.key, doc.generation(), &self.context, f)
    }
}

impl WorkspaceServer {
    /// What a request of `project_key` on `doc` with `settings` walks with, starting from the
    /// database `snapshot`.
    ///
    /// Cost: O(sections) to copy the migration sections of the document.
    pub(super) fn editor_request<'a>(
        &self,
        project_key: crate::workspace::ProjectKey,
        path: &'a PgLSPath,
        settings: Option<&'a Settings>,
        snapshot: Arc<Snapshot>,
        doc: &Document,
    ) -> EditorRequest<'a> {
        let sections = doc.migration_sections().to_vec();
        EditorRequest {
            path,
            settings,
            key: self.cache_key(project_key, doc, Some(&snapshot)),
            snapshot,
            context: MigrationContext::new(&sections, doc.statement_ranges()),
            sections,
        }
    }

    /// The indexed database snapshot, built once per snapshot.
    pub(super) fn catalog_base(&self, snapshot: &Arc<Snapshot>) -> Arc<CatalogBase> {
        #[cfg(all(feature = "db", feature = "testing"))]
        if let Some(base) = self
            .database
            .simulated
            .as_ref()
            .and_then(|simulated| simulated.catalog_base(snapshot))
        {
            return base;
        }
        let mut cached = self.catalog_base.lock();
        if let Some(base) = cached.as_ref().filter(|base| base.is_built_from(snapshot)) {
            return Arc::clone(base);
        }
        let base = Arc::new(CatalogBase::new(Arc::clone(snapshot)));
        *cached = Some(Arc::clone(&base));
        base
    }

    /// Walks the statements of `doc` that start before `end`. The walk resumes from the last
    /// checkpoint before the top-level statement that contains `start` or comes after it, and
    /// records checkpoints there and at the statement where the last edit starts, so that the
    /// next keystroke there resumes close to it. `visit` gets each statement with the file
    /// context as it is before it. Returns the catalog as a statement at `end` sees it, and the
    /// statements that were walked. `None` if the walk stopped because the document changed or
    /// the request was cancelled; it then records nothing.
    ///
    /// The walk is given all statements of the file, like lint's: those before the checkpoint
    /// and from `end` on aren't visited, but a statement sees them as in a walk of the whole
    /// file from the start, like a trigger function sees the triggers before and after it, see
    /// [`AnalysedFileContext::triggers_of`]. So what it resolves doesn't depend on where the walk
    /// resumes or ends. The first statement that looks at the statements after it is recorded,
    /// see [`WalkCache::record_lookahead`].
    ///
    /// Cost: O(statements) parse-cache lookups for the walk input, like lint's, O(statements
    /// between the checkpoint and `end`) for the walk, plus a copy of the catalog's maps for each
    /// checkpoint recorded. At 20k top-level statements (40k lines, release build), the input
    /// takes about 20 ms and a walk resumed at the edited statement about 3 ms, against about
    /// 300 ms for a walk from the start. A request whose result is cached doesn't walk.
    fn walk(
        &self,
        request: &EditorRequest,
        doc: &Document,
        start: TextSize,
        end: TextSize,
        visit: impl FnMut(&AnalysableStatement, &AnalysedFileContext),
    ) -> Option<(Catalog, Vec<AnalysableStatement>)> {
        let should_stop = self.should_stop(request.path, doc);
        let search_path = request
            .settings
            .map(|settings| settings.db.search_path.clone())
            .unwrap_or_default();
        let sections = &request.sections;

        let ranges = doc.statement_ranges();
        let request_at = ranges
            .get(ranges.partition_point(|range| range.end() <= start))
            .map_or(end, |range| range.start())
            .min(end);
        let edit_at = doc
            .edited_at()
            .and_then(|edited_at| {
                let after = ranges.partition_point(|range| range.start() <= edited_at);
                Some(ranges.get(after.checked_sub(1)?)?.start())
            })
            .filter(|edit_at| *edit_at < request_at);
        let checkpoints: Vec<TextSize> = edit_at.into_iter().chain([request_at]).collect();
        let from = request.with_walk(doc, |walk| walk.checkpoint_before(request_at, sections));

        let mut stmts = Vec::new();
        let mut unparsable = Vec::new();
        let walk_start = from.as_ref().map_or(TextSize::from(0), |from| from.at());
        let visited = |at: TextSize| walk_start <= at && at < end;
        for (i, stmt) in doc.statements().enumerate() {
            if (i + 1).is_multiple_of(STOP_CHECK_INTERVAL) && should_stop() {
                return None;
            }
            let StatementWalkInput {
                analysable: stmt,
                unparsable: skipped,
                ..
            } = if visited(stmt.range().start()) {
                doc.walk_input(stmt)
            } else {
                doc.unvisited_walk_input(stmt)
            };
            stmts.extend(stmt);
            unparsable.extend(skipped);
        }
        // The statements that the walk visits.
        let visited_stmts = stmts.partition_point(|stmt| stmt.range.start() < walk_start)
            ..stmts.partition_point(|stmt| stmt.range.start() < end);
        #[cfg(test)]
        self.walked_statements.fetch_add(
            visited_stmts.len()
                + unparsable
                    .iter()
                    .filter(|skipped| visited(skipped.range.start()))
                    .count(),
            std::sync::atomic::Ordering::Relaxed,
        );

        // The start of the top-level statement of `stmt`.
        let top_start = |stmt: &AnalysableStatement| {
            ranges
                .get(ranges.partition_point(|range| range.end() <= stmt.range.start()))
                .map_or(stmt.range.start(), |range| range.start())
        };
        // The first top-level statement that looked at the statements after it.
        let mut lookahead: Option<TextSize> = None;
        let mut previous_top = None;
        let mut visit = visit;

        let walk = pgls_walk::walk_statements(
            WalkParams {
                stmts: &stmts,
                unparsable: &unparsable,
                statement_ranges: ranges,
                catalog_base: Some(self.catalog_base(&request.snapshot)),
                search_path: &request.snapshot.expand_search_path(&search_path),
                sections,
                end,
                // Editor features show what names most likely refer to, so a `DO` block or a
                // statement that doesn't parse doesn't turn them off for the rest of the file.
                best_effort: true,
                from,
                checkpoints: &checkpoints,
                // The references of the statements, which the editor features read.
                resolve: ResolveOptions {
                    collect_references: CollectReferences::All,
                    collect_lookups: false,
                },
                should_stop: &should_stop,
            },
            |stmt, file_context| {
                let top = top_start(stmt);
                // What the walk looked at after visiting the previous statement, and before
                // this one, like the triggers of a trigger function: counted from the earlier
                // of the two.
                if file_context.take_lookahead().any() {
                    let at = previous_top.unwrap_or(top);
                    lookahead = Some(lookahead.map_or(at, |first: TextSize| first.min(at)));
                }
                visit(stmt, file_context);
                if file_context.take_lookahead().any() {
                    lookahead = Some(lookahead.map_or(top, |first: TextSize| first.min(top)));
                }
                previous_top = Some(top);
            },
        );
        if walk.stopped {
            return None;
        }
        request.with_walk(doc, |cache| {
            for state in walk.checkpoints {
                cache.record_checkpoint(state);
            }
            if let Some(at) = lookahead {
                cache.record_lookahead(at);
            }
        });
        stmts.truncate(visited_stmts.end);
        stmts.drain(..visited_stmts.start);
        Some((walk.catalog, stmts))
    }

    /// The statements of the top-level statements that intersect `range` and start before its
    /// end (or at it, for an empty range), with their references, top-level statement first. Statements that don't parse and statements with
    /// identifier parameters, whose names are placeholders, have none.
    ///
    /// Cost: what is cached is looked up, O(log statements) each. Otherwise a walk from the
    /// last checkpoint before the first statement that isn't cached to the end of `range`, see
    /// [`Self::walk`].
    pub(super) fn resolved_statements(
        &self,
        request: &EditorRequest,
        doc: &Document,
        range: TextRange,
    ) -> Vec<Arc<[ResolvedStatement]>> {
        let ranges = doc.statement_ranges();
        let first = ranges.partition_point(|statement| statement.end() < range.start());
        // Like a walk to the end of `range`, which visits the statements that start before it, or
        // at it if `range` is empty.
        let last = ranges.partition_point(|statement| {
            statement.start() < range.end() || statement.start() <= range.start()
        });
        let tops = ranges.get(first..last).unwrap_or_default();
        let mut cached: Vec<Option<Arc<[ResolvedStatement]>>> = request.with_walk(doc, |walk| {
            tops.iter().map(|top| walk.resolved(top.start())).collect()
        });
        let Some(missing_start) = tops
            .iter()
            .zip(&cached)
            .find_map(|(top, cached)| cached.is_none().then(|| top.start()))
        else {
            return cached.into_iter().flatten().collect();
        };
        let end = tops.last().map_or(range.end(), |top| top.end());
        // The index in `tops` of the top-level statement of a statement.
        let top_of = |stmt: &AnalysableStatement| {
            tops.partition_point(|top| top.start() <= stmt.range.start())
                .checked_sub(1)
        };
        let mut references = Vec::new();
        let walked = self.walk(request, doc, missing_start, end, |stmt, file_context| {
            if stmt.sql.is_none()
                || stmt.has_identifier_parameters
                || top_of(stmt)
                    .and_then(|top| cached.get(top))
                    .is_none_or(Option::is_some)
            {
                return;
            }
            // `NEW` and `OLD` as the statement's resolution sees them.
            let trigger_row = file_context
                .body_trigger_row()
                .filter(|_| stmt.is_plpgsql())
                .cloned();
            references.push((
                stmt.range,
                file_context.resolution(stmt).references.clone(),
                trigger_row,
            ));
        });

        // An outdated or cancelled request has no result.
        let Some((_, stmts)) = walked else {
            return Vec::new();
        };
        // The statements were visited in order, so the references are in the same order.
        let mut resolved: Vec<Vec<ResolvedStatement>> = tops.iter().map(|_| Vec::new()).collect();
        let mut references = references.into_iter().peekable();
        for mut stmt in stmts {
            let Some((_, stmt_references, trigger_row)) =
                references.next_if(|(stmt_range, _, _)| *stmt_range == stmt.range)
            else {
                continue;
            };
            if let Some(row) = trigger_row {
                stmt.function = stmt.function.map(|function| function.with_trigger_row(row));
            }
            if let Some(resolved) = top_of(&stmt).and_then(|top| resolved.get_mut(top)) {
                resolved.push(ResolvedStatement {
                    stmt,
                    references: stmt_references,
                });
            }
        }
        request.with_walk(doc, |walk| {
            for ((top, statements), cached) in tops.iter().zip(resolved).zip(&mut cached) {
                if cached.is_none() {
                    let statements: Arc<[ResolvedStatement]> = statements.into();
                    walk.record_resolved(top.start(), Arc::clone(&statements));
                    *cached = Some(statements);
                }
            }
        });
        cached.into_iter().flatten().collect()
    }

    /// The database snapshot as `stmt` sees it: with the objects that the statements before it
    /// create, change, or drop. The statements of a function body also see the function.
    ///
    /// Cost: see [`Self::catalog_before`].
    pub(super) fn snapshot_before(
        &self,
        request: &EditorRequest,
        doc: &Document,
        stmt: &DocumentStatement,
    ) -> Arc<Snapshot> {
        self.catalog_before(request, doc, stmt).0
    }

    /// The database snapshot as `stmt` sees it, see [`Self::snapshot_before`], and the catalog
    /// it is built from. No catalog if the request is outdated or cancelled; its result is
    /// discarded.
    ///
    /// Cost: a lookup if it was the last one built for the document. Otherwise a walk to the
    /// statement, see [`Self::walk`], and building the snapshot, which is linear in the objects
    /// that the file changed.
    pub(super) fn catalog_before(
        &self,
        request: &EditorRequest,
        doc: &Document,
        stmt: &DocumentStatement,
    ) -> (Arc<Snapshot>, Option<Arc<Catalog>>) {
        let ranges = doc.statement_ranges();
        let top = ranges
            .get(ranges.partition_point(|range| range.end() <= stmt.range().start()))
            .map_or(stmt.range().start(), |range| range.start());
        let in_body = stmt.is_embedded();
        if let Some((snapshot, catalog)) =
            request.with_walk(doc, |walk| walk.snapshot(top, in_body))
        {
            return (snapshot, Some(catalog));
        }
        let Some((catalog, _)) = self.walk(request, doc, top, stmt.range().start(), |_, _| {})
        else {
            return (Arc::clone(&request.snapshot), None);
        };
        let snapshot = catalog
            .snapshot()
            .unwrap_or_else(|| Arc::clone(&request.snapshot));
        let catalog = Arc::new(catalog);
        request.with_walk(doc, |walk| {
            walk.record_snapshot(top, in_body, Arc::clone(&snapshot), Arc::clone(&catalog))
        });
        (snapshot, Some(catalog))
    }

    /// For hover at `position`: the statement to hover in, the references whose span contains
    /// `position`, the database snapshot as the statement sees it, and the function whose
    /// parameters and variables the references can be. The statement is the innermost one at
    /// `position` (the body of a SQL function rather than its `CREATE FUNCTION`), and the function
    /// the one whose body it is in, or the PL/pgSQL function that it creates, whose declarations
    /// of variables are references too, see
    /// [`PlpgsqlNames::declarations`](pgls_resolve::PlpgsqlNames::declarations). So are the names
    /// that its statements name without an expression for them, like `x := ...` and `INTO x`, see
    /// [`PlpgsqlNames::targets`](pgls_resolve::PlpgsqlNames::targets): hover on one is in the
    /// statement that creates the function, also where the query of a statement blanks it, like
    /// an `INTO` in its middle. `None` if no statement is at `position`.
    ///
    /// Cost: the resolved statements of the statement at `position`, see
    /// [`Self::resolved_statements`], and in a PL/pgSQL function, O(targets).
    pub(super) fn hover_references(
        &self,
        request: &EditorRequest,
        doc: &Document,
        position: TextSize,
    ) -> Option<HoverReferences> {
        let mut at = doc.statements_at(position);
        let top = at.next()?;
        let stmt = at.last().unwrap_or_else(|| top.clone());
        let resolved = self.resolved_statements(request, doc, stmt.range());
        let Some((statements, resolved)) = resolved.iter().find_map(|statements| {
            let resolved = statements
                .iter()
                .find(|resolved| resolved.stmt.range == stmt.range())?;
            Some((statements, resolved))
        }) else {
            // A statement that doesn't parse, or that has identifier parameters.
            let snapshot = self.snapshot_before(request, doc, &stmt);
            return Some(HoverReferences {
                stmt,
                references: Vec::new(),
                snapshot,
                function: None,
            });
        };
        let plpgsql = ResolvedStatement::plpgsql_function(statements);
        let in_top = top.statement_offset(position);
        let on_target = plpgsql
            .and_then(|function| function.plpgsql.as_ref())
            .is_some_and(|scope| {
                scope.names.targets().iter().any(|target| {
                    target
                        .span()
                        .is_some_and(|span| span.contains_inclusive(in_top))
                })
            });
        let (stmt, resolved, function) = if on_target {
            (top, statements.first()?, plpgsql)
        } else {
            (stmt, resolved, resolved.stmt.function.as_ref().or(plpgsql))
        };
        let position = resolved.stmt.statement_offset(position);
        // Only the statement that creates the function has its declarations and the targets of
        // its statements.
        let declarations = function
            .filter(|_| resolved.stmt.function.is_none())
            .and_then(|function| function.plpgsql.as_ref())
            .into_iter()
            .flat_map(|scope| {
                let targets = scope.names.targets().iter().cloned();
                scope.names.declarations().chain(targets)
            });
        let (references, others): (Vec<_>, Vec<_>) = resolved
            .references
            .iter()
            .cloned()
            .chain(declarations)
            .partition(|reference| {
                reference
                    .span()
                    .is_some_and(|span| span.contains_inclusive(position))
            });
        // Objects that the file didn't change are the same in the database snapshot.
        let snapshot = if in_database(&references, &others) {
            Arc::clone(&request.snapshot)
        } else {
            self.snapshot_before(request, doc, &stmt)
        };
        Some(HoverReferences {
            stmt,
            references,
            snapshot,
            function: function.cloned(),
        })
    }

    /// The references whose span contains `position`, in the innermost statement at `position`
    /// (the body of a SQL function rather than its `CREATE FUNCTION`). Their spans are relative
    /// to the start of that statement, which is returned with them. Empty if the statement's
    /// text isn't the source text, like a function body with escaped quotes, since the spans
    /// would then not point into the document.
    pub(super) fn references_at(
        &self,
        request: &EditorRequest,
        doc: &Document,
        position: TextSize,
    ) -> (TextSize, Vec<Reference>) {
        let resolved = self.resolved_statements(request, doc, TextRange::empty(position));
        let Some(innermost) = resolved
            .iter()
            .flat_map(|statements| statements.iter())
            .rfind(|resolved| resolved.stmt.range.contains(position))
            .filter(|resolved| resolved.stmt.offsets.is_verbatim())
        else {
            return (TextSize::default(), Vec::new());
        };
        let start = innermost.stmt.range.start();
        let position = position - start;
        let references = innermost
            .references
            .iter()
            .filter(|reference| {
                reference
                    .span()
                    .is_some_and(|span| span.contains_inclusive(position))
            })
            .cloned()
            .collect();
        (start, references)
    }

    /// The variable, parameter or label of the PL/pgSQL function at `position` that the name at
    /// `position` declares or references, with its uses in the function. `None` if `position`
    /// isn't on such a name: a name that is a column, or that the resolver can't tell from one,
    /// has no reference to a variable. On the label of a qualified name, like `outer` of
    /// `outer.total`, the label.
    ///
    /// Cost: O(function at `position`) to locate its declarations, see
    /// [`Document::plpgsql_declarations`], and the resolved statements of the function, see
    /// [`Self::resolved_statements`].
    pub(super) fn plpgsql_symbol_at(
        &self,
        request: &EditorRequest,
        doc: &Document,
        position: TextSize,
    ) -> Option<PlpgsqlSymbolUses> {
        let function = doc.statements_at(position).next()?;
        let declarations = doc.plpgsql_declarations(&function)?;
        // Where the labels are declared, by their index.
        let mut labels = Vec::new();
        // The uses of every variable and label of the function.
        let mut uses = Vec::new();
        for statements in self.resolved_statements(request, doc, function.range()) {
            for resolved in statements.iter() {
                let stmt = &resolved.stmt;
                if !function.range().contains_range(stmt.range) {
                    continue;
                }
                // The statement that creates the function has the targets of its statements.
                let (context, references) = match &stmt.function {
                    Some(context) if context.plpgsql.is_some() => {
                        (context, resolved.references.as_slice())
                    }
                    Some(_) => continue,
                    None => {
                        let Some(context) = ResolvedStatement::plpgsql_function(&statements) else {
                            continue;
                        };
                        let Some(scope) = &context.plpgsql else {
                            continue;
                        };
                        labels = scope
                            .names
                            .labels
                            .iter()
                            .map(|label| label.declaration.map(|span| stmt.document_range(span)))
                            .collect();
                        (context, scope.names.targets())
                    }
                };
                for reference in references {
                    if let Some((symbol, span)) =
                        context.plpgsql_symbol(reference).zip(reference.span())
                    {
                        uses.push((stmt.document_range(span), symbol));
                    }
                }
            }
        }
        uses.sort_by_key(|(range, _)| range.start());
        let on = |range: &TextRange| range.contains_inclusive(position);
        let declared = |declarations: &[Option<TextRange>]| {
            declarations
                .iter()
                .position(|declaration| declaration.as_ref().is_some_and(on))
        };
        // The innermost name: the label rather than `outer.total`.
        let symbol = declared(&declarations)
            .map(PlpgsqlSymbol::Datum)
            .or_else(|| declared(&labels).map(PlpgsqlSymbol::Label))
            .or_else(|| {
                uses.iter()
                    .filter(|(range, _)| on(range))
                    .min_by_key(|(range, _)| range.len())
                    .map(|(_, symbol)| *symbol)
            })?;
        let declaration = match symbol {
            PlpgsqlSymbol::Datum(dno) => declarations.get(dno),
            PlpgsqlSymbol::Label(index) => labels.get(index),
        };
        Some(PlpgsqlSymbolUses {
            declaration: declaration.copied().flatten(),
            references: uses
                .into_iter()
                .filter_map(|(range, of)| (of == symbol).then_some(range))
                .collect(),
        })
    }
}

/// Whether hover finds what `references` resolve to in the database snapshot: objects that the
/// file didn't change, and columns of CTEs and subqueries. `others` are the other references of
/// the statement.
fn in_database(references: &[Reference], others: &[Reference]) -> bool {
    // The statement references each relation that it takes columns from.
    let unchanged_relation = |schema: &str, name: &str| {
        references.iter().chain(others).any(|reference| {
            matches!(
                reference,
                Reference::Relation { relation, .. }
                    if relation.schema == schema
                        && relation.name == name
                        && relation.origin == Origin::Database
            )
        })
    };
    !references.is_empty()
        && references.iter().all(|reference| match reference {
            Reference::Relation { relation, .. } => relation.origin == Origin::Database,
            Reference::Function { function, .. } => function.origin == Origin::Database,
            Reference::Column {
                source: ColumnSource::Relation { schema, name },
                ..
            } => unchanged_relation(schema, name),
            Reference::Column { .. } => true,
            Reference::Type { type_info, .. } | Reference::EnumLiteral { type_info, .. } => {
                type_info.origin == Origin::Database
            }
            // The catalog only has the operators of the database.
            Reference::Operator { .. } => true,
            // Parameters, variables and labels belong to a function of the file.
            Reference::Parameter { .. }
            | Reference::Variable { .. }
            | Reference::Field { .. }
            | Reference::Label { .. } => false,
            // The columns of a `*` can come from objects that the file changed, and so can the
            // relations behind CTEs and aliases.
            Reference::Star { .. } | Reference::Cte { .. } | Reference::Alias { .. } => false,
            // The catalog doesn't tell where schemas and roles come from.
            Reference::Schema { .. } | Reference::Role { .. } => false,
        })
}
