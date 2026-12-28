use std::{collections::HashSet, ops::Range, sync::Arc};

use pgls_catalog::{Catalog, CatalogBase, Session, TransactionMode};
use pgls_query_ext::plpgsql_compile::PlpgsqlCompiled;
use pgls_text_size::{TextRange, TextSize};

use crate::{
    AnalysableStatement, AnalysedFileContext, Direction, Lookahead, ResolveOptions, Unit,
    UnparsableStatement,
};

pub struct WalkParams<'a> {
    /// The statements that parse, in file order, including the statements of SQL function
    /// bodies after their function.
    pub stmts: &'a [AnalysableStatement],
    /// The top-level statements that don't parse, in file order.
    pub unparsable: &'a [UnparsableStatement],
    /// The ranges of all top-level statements of the file, parsed or not, in order. The walk
    /// counts the statements of a section and of its queries with them, also when it is only
    /// given some of the statements, see [`Unit::implicit_blocks`].
    pub statement_ranges: &'a [TextRange],
    /// The database snapshot the catalog starts from.
    pub catalog_base: Option<Arc<CatalogBase>>,
    /// Explicit search path at the start of the file.
    pub search_path: &'a [String],
    /// The sections of a migration file, like dbmate's up and down migrations. Without sections,
    /// the whole file is one migration.
    pub sections: &'a [Unit],
    /// The walk visits the statements that start before `end`.
    pub end: TextSize,
    /// Whether the catalog resolves names as well as it can after statements it can't follow,
    /// like a `DO` block, see [`Catalog::best_effort`]. Editor features show what names most
    /// likely refer to; lint only reports what is certain.
    pub best_effort: bool,
    /// Resumes a walk where it stopped instead of starting at the beginning of the file. The
    /// statements may then be those from [`WalkState::at`] on, or all of them: those before it
    /// aren't visited, but what looks at the statements before the current one, like
    /// [`AnalysedFileContext::triggers_of`], sees them, as in a walk from the start.
    pub from: Option<WalkState>,
    /// The starts of top-level statements where to record the state of the walk, in file
    /// order, see [`Walk::checkpoints`].
    pub checkpoints: &'a [TextSize],
    /// What the resolution of each statement collects, see
    /// [`AnalysedFileContext::resolution`].
    pub resolve: ResolveOptions,
    /// Checked every [`STOP_CHECK_INTERVAL`] statements. The walk stops when it returns `true`,
    /// e.g. because the document changed or the request was cancelled.
    pub should_stop: &'a dyn Fn() -> bool,
}

/// How many statements the walk visits between two checks of [`WalkParams::should_stop`]. The
/// check takes a lock, and 64 statements take about a millisecond to walk.
pub const STOP_CHECK_INTERVAL: usize = 64;

/// The state of a walk before a top-level statement: the catalog and the session after the
/// statements before it. It only depends on the text before the statement, the section the
/// statement is in, and the parameters of the walk other than the statements.
///
/// That also holds after statements that look at the statements after them, see
/// [`crate::Lookahead`]. Only two things of the walk itself do: the row and the transition tables
/// of the triggers of a PL/pgSQL trigger function ([`AnalysedFileContext::begin_body`]), and the
/// findings of a statement of a PL/pgSQL function body ([`AnalysedFileContext::resolution`]). They
/// end up in the references, the findings and the output of the statements of the body, and the
/// output only in the catalog that the later statements of the body see, which is dropped after
/// the body. The state takes nothing of a PL/pgSQL function body but its text, and a `DO` block
/// neither has triggers nor looks ahead. What the rules look at doesn't change the state.
#[derive(Clone)]
pub struct WalkState {
    at: TextSize,
    /// The start of the migration section that `at` is in, or `None` before the first section.
    /// Not zero there: a section can start at zero, after an edit that removes the statements
    /// before its marker, and the state before it has no transaction mode of a section.
    section_start: Option<TextSize>,
    catalog: Catalog,
    session: Session,
    /// In a down section, the catalog after the up sections before it.
    up_catalog: Option<Catalog>,
    /// The start of the query whose implicit transaction block the session is in.
    implicit_block: Option<TextSize>,
    /// See [`CatalogFunctions`].
    catalog_functions: CatalogFunctions,
}

impl WalkState {
    /// The start of the statement before which the walk stopped.
    pub fn at(&self) -> TextSize {
        self.at
    }

    /// The whole state as text, which is the same for two walks over the same text before
    /// [`Self::at`], for the self-checks of builds with debug assertions.
    ///
    /// Cost: see [`Catalog::debug_state`].
    #[cfg(debug_assertions)]
    pub fn debug_state(&self) -> String {
        // No rest pattern, so that a new field has to be added here.
        let Self {
            at,
            section_start,
            catalog,
            session,
            up_catalog,
            implicit_block,
            catalog_functions: CatalogFunctions { names, body },
        } = self;
        let mut names: Vec<&String> = names.iter().collect();
        names.sort_unstable();
        format!(
            "at {at:?}, section {section_start:?}, implicit block {implicit_block:?}\nfunctions {names:?} {body:?}\nsession {session:?}\n{}up {:?}",
            catalog.debug_state(),
            up_catalog.as_ref().map(Catalog::debug_state)
        )
    }

    /// [`Catalog::debug_state`] of the catalog that the statement at [`Self::at`] sees.
    #[cfg(debug_assertions)]
    pub fn debug_catalog(&self) -> String {
        self.catalog.debug_state()
    }

    /// Whether `sections` put the statement at [`Self::at`] in the section it was in when the
    /// walk stopped. A marker inserted right before the statement changes that, even though the
    /// text before the statement's old start is the same.
    pub fn fits(&self, sections: &[Unit]) -> bool {
        let section_start = sections
            .iter()
            .take_while(|section| section.range.start() <= self.at)
            .last()
            .map(|section| section.range.start());
        section_start == self.section_start
    }
}

pub struct Walk {
    /// The catalog as a statement at [`WalkParams::end`] sees it.
    pub catalog: Catalog,
    /// The explicit search path of the session there.
    pub search_path: Vec<String>,
    /// The state of the walk at each of [`WalkParams::checkpoints`] that it got to: before the
    /// first statement that starts at or after it. Resuming from it walks like walking from the
    /// start of the file, as long as the text before it doesn't change.
    pub checkpoints: Vec<WalkState>,
    /// The top-level statements that looked at the statements after them, by their start, in file
    /// order, with the statements of their function body and what the walk itself looked at for
    /// them, like the triggers of a trigger function. An edit after them can change their
    /// diagnostics and references, see [`Lookahead`].
    pub looked_ahead: Vec<(TextSize, Lookahead)>,
    /// Set when [`WalkParams::should_stop`] stopped the walk before `end`. The catalog is then
    /// that of where it stopped.
    pub stopped: bool,
}

/// Walks the statements like the database runs them: the catalog and the session follow the
/// statements, so that each statement sees the objects that the statements before it create,
/// change or drop. `visit` gets each statement with the file context as it is before it.
/// Returns the catalog as a statement at [`WalkParams::end`] sees it, and the states at the
/// checkpoints.
///
/// - Each migration section runs in a session and transaction of its own. A down section runs
///   after the up sections before it, and its changes don't carry into the next section.
/// - A top-level statement that doesn't parse taints the catalog if it may have changed it.
/// - The statements of SQL function bodies are visited, but they don't run. A statement that
///   calls a function of the file or of the database whose body may change the catalog taints
///   it, see [`CatalogFunctions`].
/// - The statements and expressions of PL/pgSQL bodies are visited with the function's variables
///   in scope. They don't run either, but each sees the changes of the statements of its body
///   before it, see [`AnalysedFileContext::apply_body_statement`]. Those of a `DO` block see the
///   catalog from before it and change the session, since they run with the `DO`, see
///   [`AnalysedFileContext::in_do_block`]. After them, the `DO` taints the catalog if its body
///   may change it, like the body of a PL/pgSQL function, see [`CatalogFunctions`].
/// - The names of a statement with identifier parameters, like psql's `:name`, are placeholders.
///   Such a statement is visited and applied to the session (its locks and its effect on the
///   transaction), but if it may change the catalog, it taints it instead of being applied to it.
///
/// The file context only knows the statements that the walk is given, except for
/// [`AnalysedFileContext::stmt_count`] and the queries that run in an implicit transaction
/// block, which [`WalkParams::statement_ranges`] tell.
pub fn walk_statements(
    params: WalkParams<'_>,
    mut visit: impl FnMut(&AnalysableStatement, &AnalysedFileContext),
) -> Walk {
    let roots: Vec<&pgls_query::NodeEnum> = params.stmts.iter().map(|s| &*s.root).collect();

    // The catalog after the up sections so far.
    let mut catalog = params
        .catalog_base
        .map_or_else(Catalog::without_database, Catalog::from_base);
    if params.best_effort {
        catalog = catalog.best_effort();
    }
    let mut unparsable = params.unparsable.iter().peekable();
    let mut from = params.from;
    // The walk can't record the states before where it resumes.
    let resumes_at = from.as_ref().map_or(TextSize::from(0), WalkState::at);
    // The state already has what those that don't parse did to the catalog.
    while unparsable
        .next_if(|skipped| skipped.range.start() < resumes_at)
        .is_some()
    {}
    let mut checkpoint_at = params
        .checkpoints
        .iter()
        .copied()
        .filter(|at| *at >= resumes_at)
        .peekable();
    let mut checkpoints = Vec::new();
    let mut looked_ahead: Vec<(TextSize, Lookahead)> = Vec::new();
    // The start of the top-level statement that the current statement is or is in.
    let mut top = resumes_at;
    let mut catalog_functions = from
        .as_ref()
        .map(|from| from.catalog_functions.clone())
        .unwrap_or_default();
    let mut visited = 0usize;
    let mut search_path = params.search_path.to_vec();
    for unit in migration_units(params.stmts, params.sections) {
        if unit.start >= params.end {
            break;
        }
        if from.as_ref().is_some_and(|from| unit.end <= from.at) {
            continue;
        }
        let is_down = unit
            .section
            .is_some_and(|section| section.direction == Direction::Down);
        let mut implicit_block = None;
        // The statements of the unit before where the walk resumes, which it doesn't visit.
        let mut skipped = 0;
        let (unit_catalog, session) = match from.take() {
            Some(from) => {
                skipped = params
                    .stmts
                    .get(unit.stmts.clone())
                    .unwrap_or_default()
                    .iter()
                    .position(|stmt| stmt.range.start() >= from.at)
                    .unwrap_or(unit.stmts.len());
                debug_assert_eq!(
                    from.section_start,
                    unit.section.map(|section| section.range.start()),
                    "the state fits the sections"
                );
                if let Some(up_catalog) = from.up_catalog {
                    catalog = up_catalog;
                }
                implicit_block = from.implicit_block;
                (from.catalog, from.session)
            }
            None => {
                let unit_catalog = if is_down {
                    catalog.clone()
                } else {
                    std::mem::replace(&mut catalog, Catalog::without_database())
                };
                // Each section runs in a session and transaction of its own.
                let session = Session::new(params.search_path.to_vec()).with_transaction_mode(
                    unit.section
                        .map_or(TransactionMode::Unknown, transaction_mode),
                );
                (unit_catalog, session)
            }
        };
        // The units split the statements, so their ranges lie inside them.
        let unit_stmts = params.stmts.get(unit.stmts.clone()).unwrap_or_default();
        let stmts = unit_stmts.get(skipped..).unwrap_or_default();
        let unit_unparsable = {
            let starts = |end: TextSize| {
                params
                    .unparsable
                    .partition_point(|skipped| skipped.range.start() < end)
            };
            params
                .unparsable
                .get(starts(unit.start)..starts(unit.end))
                .unwrap_or_default()
        };
        // The last statement of the unit, including those that don't parse. The statements of a
        // function body end within their `CREATE FUNCTION`.
        let last = unit_stmts
            .iter()
            .filter(|stmt| stmt.function.is_none())
            .map(|stmt| (stmt.range, stmt.sql.as_deref()))
            .chain(
                unit_unparsable
                    .iter()
                    .map(|skipped| (skipped.range, Some(skipped.sql.as_str()))),
            )
            .max_by_key(|(range, _)| range.end());
        let last_end = last.map_or(TextSize::default(), |(range, _)| range.end());
        // Without the text of the last statement, assume that it ends with a semicolon. Lint
        // still checks the fixes that rely on it on the file.
        let terminated = last
            .and_then(|(_, sql)| sql)
            .is_none_or(|sql| sql.trim_end().ends_with(';'));
        let statements_before = |offset: TextSize| {
            params
                .statement_ranges
                .partition_point(|statement| statement.start() < offset)
        };
        // The blocks that don't end before the statement, which comes after those before it.
        let mut implicit_blocks = unit
            .section
            .into_iter()
            .flat_map(|section| section.implicit_blocks(params.statement_ranges))
            .peekable();
        let mut file_context = AnalysedFileContext::new(
            roots.get(unit.stmts.clone()).unwrap_or_default(),
            unit_catalog,
            session,
        )
        .without_body_stmts(|position| {
            unit_stmts
                .get(position)
                .is_some_and(|stmt| stmt.function.is_some())
        })
        .with_resolve_options(params.resolve)
        .with_positions(
            unit_stmts.iter().map(|stmt| stmt.range.start()).collect(),
            last_end,
            terminated,
        )
        .with_stmt_count(statements_before(unit.end) - statements_before(unit.start));
        file_context.skip_to(skipped);
        let state = |at: TextSize,
                     file_context: &AnalysedFileContext,
                     catalog: &Catalog,
                     implicit_block: Option<TextSize>,
                     catalog_functions: &CatalogFunctions| WalkState {
            at,
            section_start: unit.section.map(|section| section.range.start()),
            catalog: file_context.catalog().clone(),
            session: file_context.session().clone(),
            up_catalog: is_down.then(|| catalog.clone()),
            implicit_block,
            catalog_functions: catalog_functions.clone(),
        };

        for stmt in stmts {
            if stmt.range.start() >= params.end {
                break;
            }
            visited += 1;
            if visited.is_multiple_of(STOP_CHECK_INTERVAL) && (params.should_stop)() {
                return Walk {
                    search_path: file_context.session().search_path().to_vec(),
                    catalog: file_context.into_catalog(),
                    checkpoints,
                    looked_ahead,
                    stopped: true,
                };
            }
            let runs = stmt.function.is_none();
            if runs {
                file_context.end_body();
                top = stmt.range.start();
            }
            while let Some(at) = checkpoint_at.next_if(|at| stmt.range.start() >= *at) {
                skip_unparsable(&mut unparsable, at, &mut file_context);
                checkpoints.push(state(
                    at,
                    &file_context,
                    &catalog,
                    implicit_block,
                    &catalog_functions,
                ));
            }
            if runs {
                while implicit_blocks
                    .next_if(|block| block.end() <= stmt.range.start())
                    .is_some()
                {}
                let block = implicit_blocks
                    .peek()
                    .filter(|block| block.contains(stmt.range.start()))
                    .map(|block| block.start());
                if block != implicit_block {
                    if implicit_block.is_some() {
                        file_context.end_implicit_block();
                    }
                    if block.is_some() {
                        file_context.begin_implicit_block();
                    }
                    implicit_block = block;
                }
            }
            skip_unparsable(&mut unparsable, stmt.range.start(), &mut file_context);
            if stmt.is_plpgsql()
                && let Some(function) = &stmt.function
            {
                file_context.begin_body(function);
            }

            visit(stmt, &file_context);

            // The names of a statement with identifier parameters are placeholders, so the
            // catalog can't follow its changes. Its locks and its effect on the transaction are
            // still those of the statement.
            let placeholders = stmt.has_identifier_parameters && !is_plain_query(&stmt.root);
            if runs && placeholders {
                file_context.taint_catalog();
            }
            // Before `next`, which drops the resolution of the statement. Whether a PL/pgSQL
            // function may change the catalog was recorded with its `CREATE FUNCTION`.
            if stmt.is_plpgsql() {
                file_context.apply_body_statement(stmt);
            } else if stmt.function.is_some() {
                catalog_functions.record_body_statement(stmt, &file_context);
            }
            if runs {
                catalog_functions.end_body();
            }
            // A `DO` block that only reads or writes rows leaves the catalog as it is.
            let updates_catalog = !placeholders
                && !(runs
                    && matches!(*stmt.root, pgls_query::NodeEnum::DoStmt(_))
                    && !catalog_functions.body_may_change_catalog(
                        stmt,
                        false,
                        &DatabaseCalls::of(&file_context),
                    ));
            file_context.next(runs, updates_catalog);
            // After everything that was done for the statement, by the walk and by `visit`.
            let lookahead = file_context.take_lookahead();
            if lookahead.any() {
                match looked_ahead.last_mut() {
                    Some((start, seen)) if *start == top => seen.merge(lookahead),
                    _ => looked_ahead.push((top, lookahead)),
                }
            }

            if runs {
                // Reading the bodies of the functions it calls can't taint it any more.
                let database = DatabaseCalls::of(&file_context);
                if !file_context.catalog().is_tainted()
                    && catalog_functions.called_by(&stmt.root, &database)
                {
                    file_context.taint_catalog();
                } else {
                    catalog_functions.record_function(
                        stmt,
                        file_context.session().check_function_bodies(),
                        &database,
                    );
                }
            }
        }

        file_context.end_body();
        while let Some(at) = checkpoint_at.next_if(|at| *at < unit.end && *at <= params.end) {
            skip_unparsable(&mut unparsable, at, &mut file_context);
            checkpoints.push(state(
                at,
                &file_context,
                &catalog,
                implicit_block,
                &catalog_functions,
            ));
        }
        skip_unparsable(&mut unparsable, unit.end.min(params.end), &mut file_context);
        // The section that contains `end` decides what a statement there sees.
        if params.end < unit.end {
            return Walk {
                search_path: file_context.session().search_path().to_vec(),
                catalog: file_context.into_catalog(),
                checkpoints,
                looked_ahead,
                stopped: false,
            };
        }
        search_path = file_context.session().search_path().to_vec();
        if !is_down {
            catalog = file_context.into_catalog();
        }
    }
    Walk {
        catalog,
        search_path,
        checkpoints,
        looked_ahead,
        stopped: false,
    }
}

/// Moves past the statements that don't parse and start before `before`. Those that may have
/// changed the catalog taint it.
fn skip_unparsable<'a>(
    unparsable: &mut std::iter::Peekable<impl Iterator<Item = &'a UnparsableStatement>>,
    before: TextSize,
    file_context: &mut AnalysedFileContext,
) {
    while let Some(skipped) = unparsable.next_if(|skipped| skipped.range.start() < before) {
        if may_change_catalog(&skipped.sql) {
            file_context.taint_catalog();
        }
    }
}

/// The functions of the file whose bodies may change the catalog, by name. The catalog can't
/// follow what a call to one of them does, so a statement that calls one taints it, like `CALL`
/// does.
///
/// - SQL functions may if a statement of their body may, unless Postgres rejects their body, see
///   [`Self::record_body_statement`].
/// - PL/pgSQL functions may if their body has a statement that may, or dynamic SQL, see
///   [`Self::body_may_change_catalog`], unless Postgres rejects their body, see
///   [`Self::record_function`]. So may a `DO` block, which runs its body in place.
/// - Functions in other languages, like PL/Python or C, always may, except `internal` ones: they
///   are built-in functions under another name.
///
/// Functions of the file are known by their name only, without schema or arguments: a call to
/// any function of that name taints the catalog. A call to a function of the database taints it
/// if a function of the database snapshot that the call may run may change the catalog, see
/// [`Self::database_function_may_change_catalog`].
///
/// Cost: one pass over the nodes of each statement that runs, once the file created such a
/// function or with a database, and of each statement of a function body. A PL/pgSQL body is
/// parsed once, when the statement that creates the function or the `DO` block runs. The
/// statements of a SQL body from the first one that may change the catalog on are resolved,
/// which lint does anyway. With a database, a lookup of each function a statement calls, and a
/// parse of the bodies of the database functions in SQL and PL/pgSQL that it calls.
#[derive(Clone, Default)]
struct CatalogFunctions {
    names: Arc<HashSet<String>>,
    /// The SQL function whose body statements the walk is visiting, recorded by
    /// [`Self::end_body`] at the next statement that runs.
    body: Option<FunctionBody>,
}

/// The statements so far of the body of a SQL function.
#[derive(Debug, Clone)]
struct FunctionBody {
    name: String,
    /// Whether a statement may change the catalog, or calls a function that may.
    changes_catalog: bool,
    /// Whether Postgres rejects a statement, so that it doesn't create the function. Only the
    /// statements from the first one that may change the catalog on are looked at.
    rejected: bool,
}

impl FunctionBody {
    /// Whether Postgres certainly rejects `stmt`, a statement of a SQL function body, when it
    /// creates the function: it validates the body while `check_function_bodies` is on
    /// ([`fmgr_sql_validator`]), and the statement has findings, under the conditions in which
    /// the analyser reports them. Computes the resolution of the statement, which lint shares.
    ///
    /// [`fmgr_sql_validator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L890
    fn rejects(stmt: &AnalysableStatement, file_context: &AnalysedFileContext) -> bool {
        file_context.session().check_function_bodies()
            && file_context.catalog().has_base()
            && !file_context.catalog().is_tainted()
            && !stmt.has_identifier_parameters
            && !stmt.has_unknown_values
            && !file_context.resolution(stmt).findings.is_empty()
    }
}

impl CatalogFunctions {
    /// Records `stmt`, a statement of a SQL function body, the current statement of
    /// `file_context`. A body statement that may change the catalog, or that calls a function
    /// that may, makes the function one that may, unless Postgres rejects its body.
    fn record_body_statement(
        &mut self,
        stmt: &AnalysableStatement,
        file_context: &AnalysedFileContext,
    ) {
        let Some(function) = &stmt.function else {
            return;
        };
        let name = &function.function_name;
        if self.names.contains(name) {
            return;
        }
        if self.body.as_ref().is_none_or(|body| &body.name != name) {
            self.end_body();
            self.body = Some(FunctionBody {
                name: name.clone(),
                changes_catalog: false,
                rejected: false,
            });
        }
        let changes_catalog = !is_plain_query(&stmt.root)
            || self.called_by(&stmt.root, &DatabaseCalls::of(file_context));
        let Some(body) = self.body.as_mut() else {
            return;
        };
        body.changes_catalog |= changes_catalog;
        if body.changes_catalog && !body.rejected {
            body.rejected = FunctionBody::rejects(stmt, file_context);
        }
    }

    /// Records the function whose body statements came last, if it may change the catalog.
    fn end_body(&mut self) {
        if let Some(body) = self.body.take()
            && body.changes_catalog
            && !body.rejected
        {
            Arc::make_mut(&mut self.names).insert(body.name);
        }
    }

    /// Records the function that `stmt` creates if it isn't a SQL function, whose body
    /// statements [`Self::record_body_statement`] gets. A `CREATE FUNCTION` without a language
    /// has a SQL body, or fails. Procedures only run with `CALL`, which taints the catalog
    /// anyway.
    ///
    /// Postgres rejects a PL/pgSQL function whose body libpg_query's PL/pgSQL parser rejects,
    /// unless only because it parses without a catalog: it compiles the body with the same
    /// parser while `check_function_bodies` is on ([`plpgsql_validator`]).
    ///
    /// [`plpgsql_validator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_handler.c#L442
    fn record_function(
        &mut self,
        stmt: &AnalysableStatement,
        check_function_bodies: bool,
        database: &DatabaseCalls,
    ) {
        use pgls_query::Node;
        use pgls_query_ext::function_body::Language;
        let pgls_query::NodeEnum::CreateFunctionStmt(create_fn) = &*stmt.root else {
            return;
        };
        let Some(language) = Language::of(create_fn) else {
            return;
        };
        let Some(name) = create_fn.funcname.last().and_then(Node::string_value) else {
            return;
        };
        if create_fn.is_procedure
            || matches!(language, Language::Sql | Language::Internal)
            || self.names.contains(name)
        {
            return;
        }
        let may_change_catalog = language != Language::PlPgSql
            || self.body_may_change_catalog(stmt, !check_function_bodies, database);
        if may_change_catalog {
            Arc::make_mut(&mut self.names).insert(name.to_owned());
        }
    }

    /// Whether running the PL/pgSQL body of `stmt`, a `CREATE FUNCTION` or a `DO` block, may
    /// change the catalog, see [`crate::plpgsql::may_change_catalog`]. It may if the body isn't
    /// one that the walk can read, like a `DO` block in another language, or if libpg_query can't
    /// compile it without a catalog. A body that Postgres rejects only runs if
    /// `runs_if_rejected`: Postgres creates a function without compiling its body while
    /// `check_function_bodies` is off, but it always compiles the body of a `DO` block before it
    /// runs it ([`plpgsql_inline_handler`]).
    ///
    /// Cost: see [`crate::plpgsql::may_change_catalog`], and [`AnalysableStatement::plpgsql_body`]
    /// unless the caller passed the body.
    ///
    /// [`plpgsql_inline_handler`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_handler.c#L316
    fn body_may_change_catalog(
        &self,
        stmt: &AnalysableStatement,
        runs_if_rejected: bool,
        database: &DatabaseCalls,
    ) -> bool {
        stmt.plpgsql_body()
            .is_none_or(|body| match body.compiled() {
                PlpgsqlCompiled::Function(function) => crate::plpgsql::may_change_catalog(
                    &body,
                    function,
                    |stmt| self.called_by(stmt, database),
                    |name| {
                        self.names.contains(name)
                            || self.call_may_change_catalog(None, name, database)
                    },
                    !self.names.is_empty() || database.catalog.has_base(),
                ),
                PlpgsqlCompiled::RejectedWithoutCatalog(_) => true,
                PlpgsqlCompiled::Rejected(_) => runs_if_rejected,
            })
    }

    /// Whether `stmt` calls one of the functions, or a database function that may change the
    /// catalog, when it runs, see [`pgls_query::NodeEnum::evaluated_nodes`]: creating a table
    /// doesn't call the functions of its defaults, nor creating a function those of its body.
    fn called_by(&self, stmt: &pgls_query::NodeEnum, database: &DatabaseCalls) -> bool {
        if self.names.is_empty() && !database.catalog.has_base() {
            return false;
        }
        stmt.evaluated_calls().any(|name| {
            self.names.contains(name.name)
                || self.call_may_change_catalog(name.schema, name.name, database)
        })
    }

    /// Whether a call to the function `name`, in `schema` or on the search path, may run a
    /// database function that may change the catalog, whatever its arguments, see
    /// [`Self::database_function_may_change_catalog`]. Functions that the file created or
    /// replaced are [`Self::names`]' concern.
    ///
    /// Only volatile functions may: Postgres runs the statements of a `STABLE` or `IMMUTABLE`
    /// SQL or PL/pgSQL function read-only, and rejects those that aren't, like DDL
    /// ([`init_execution_state`], [`_SPI_execute_plan`] with the function's [`fn_readonly`]).
    /// A volatile function that one calls isn't read-only, but such a call is rare, and
    /// functions in other languages that aren't volatile are taken to keep the catalog as it
    /// is too.
    ///
    /// [`init_execution_state`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L747
    /// [`_SPI_execute_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2653
    /// [`fn_readonly`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L662
    fn call_may_change_catalog(
        &self,
        schema: Option<&str>,
        name: &str,
        database: &DatabaseCalls,
    ) -> bool {
        database
            .catalog
            .functions(schema, name, database.search_path)
            .found()
            .is_some_and(|overloads| {
                overloads
                    .iter()
                    .filter(|overload| {
                        overload
                            .volatility
                            .is_none_or(|volatility| volatility == pgls_catalog::Behavior::Volatile)
                    })
                    .filter_map(|overload| overload.id)
                    .any(|id| self.database_function_may_change_catalog(id, database))
            })
    }

    /// Whether running the database function whose `pg_proc.oid` is `id` may change the
    /// catalog, from its definition in the snapshot, like a function of the file: a PL/pgSQL
    /// body like [`Self::body_may_change_catalog`], a SQL body if one of its statements isn't a
    /// plain query or calls a function that may, like [`Self::record_body_statement`]. A
    /// function in any other language may, except `internal` functions and the C functions of
    /// `pg_catalog`, which are built-in. So may a body that doesn't parse or compile.
    ///
    /// The functions that the body calls are looked up as the statement sees them, and decided
    /// the same way, but each function only once per decision, see [`DatabaseCalls::read`]: a
    /// function that the decision is already reading is decided by the rest of that body.
    ///
    /// Cost: a lookup of each function that the body calls, and of each function they call, up
    /// to [`DATABASE_FUNCTION_BODIES_MAX`] functions. Each body is parsed once per file, see
    /// [`AnalysedFileContext::database_function_body`].
    fn database_function_may_change_catalog(&self, id: i64, database: &DatabaseCalls) -> bool {
        let Some(function) = database.catalog.database_function(id) else {
            return false;
        };
        match function.language.as_str() {
            "internal" => return false,
            "c" if function.schema == "pg_catalog" => return false,
            "sql" | "plpgsql" => {}
            _ => return true,
        }
        match database.read(id) {
            Read::First => {}
            Read::Again => return false,
            Read::TooMany => return true,
        }
        let body = database.file_context.database_function_body(function);
        body.changes_catalog
            || body.calls.iter().any(|(schema, name)| {
                self.names.contains(name)
                    || self.call_may_change_catalog(schema.as_deref(), name, database)
            })
    }
}

/// What the body of a database function in SQL or PL/pgSQL says about whether running it may
/// change the catalog, apart from what the functions it calls do, see
/// [`CatalogFunctions::database_function_may_change_catalog`].
pub(crate) struct DatabaseFunctionBody {
    /// Whether the body itself may change the catalog: a PL/pgSQL body like
    /// [`CatalogFunctions::body_may_change_catalog`] without its calls, or a SQL body with a
    /// statement that isn't a plain query. So may a body that doesn't parse or compile.
    changes_catalog: bool,
    /// The functions that the body calls, by schema and name, sorted and without duplicates.
    /// The calls of PL/pgSQL expressions have no schema.
    calls: Vec<(Option<String>, String)>,
}

impl DatabaseFunctionBody {
    /// What the definition of `function`, a function in SQL or PL/pgSQL, says.
    ///
    /// Cost: a parse of the definition, see [`crate::plpgsql::may_change_catalog`] for a
    /// PL/pgSQL body, and a parse of each statement of a SQL body.
    pub(crate) fn of(function: &pgls_catalog::Function) -> Self {
        use pgls_query_ext::{function_body::sql_function_body, plpgsql_body::PlpgsqlBody};
        let calls = std::cell::RefCell::new(Vec::new());
        let record = |stmt: &pgls_query::NodeEnum| {
            calls.borrow_mut().extend(
                stmt.evaluated_calls()
                    .map(|name| (name.schema.map(str::to_owned), name.name.to_owned())),
            );
            false
        };
        let changes_catalog = function
            .definition
            .as_deref()
            .and_then(|definition| {
                let root = pgls_query::parse(definition).ok()?.into_root()?;
                Some((definition, root))
            })
            .is_none_or(|(definition, root)| {
                if function.language == "plpgsql" {
                    return PlpgsqlBody::of(&root, definition).is_none_or(|body| {
                        match body.compiled() {
                            PlpgsqlCompiled::Function(compiled) => {
                                crate::plpgsql::may_change_catalog(
                                    &body,
                                    compiled,
                                    record,
                                    |name| {
                                        calls.borrow_mut().push((None, name.to_owned()));
                                        false
                                    },
                                    true,
                                )
                            }
                            PlpgsqlCompiled::RejectedWithoutCatalog(_)
                            | PlpgsqlCompiled::Rejected(_) => true,
                        }
                    });
                }
                sql_function_body(&root, definition).iter().any(|stmt| {
                    pgls_query::parse(&stmt.sql)
                        .ok()
                        .and_then(|parsed| parsed.into_root())
                        .is_none_or(|root| !is_plain_query(&root) || record(&root))
                })
            });
        let mut calls = calls.into_inner();
        calls.sort_unstable();
        calls.dedup();
        Self {
            changes_catalog,
            calls,
        }
    }
}

/// How many bodies of database functions [`CatalogFunctions::database_function_may_change_catalog`]
/// reads to decide whether a statement may change the catalog, through the functions it calls and
/// those they call. A function that calls more is taken to change it. Calls rarely go more than
/// a few functions deep.
const DATABASE_FUNCTION_BODIES_MAX: usize = 64;

/// Where [`CatalogFunctions`] looks up the database functions that a statement calls: the
/// catalog and the search path before it, the bodies that the file context read, and the
/// functions whose bodies the decision read.
struct DatabaseCalls<'c, 'a> {
    file_context: &'c AnalysedFileContext<'a>,
    catalog: &'c Catalog,
    search_path: &'c [String],
    /// The `pg_proc.oid` of each database function whose body the decision read, see
    /// [`Self::read`].
    read: std::cell::RefCell<Vec<i64>>,
}

/// Whether [`DatabaseCalls::read`] reads a body.
enum Read {
    First,
    /// The decision read the body already, or is reading it.
    Again,
    /// The decision read [`DATABASE_FUNCTION_BODIES_MAX`] bodies.
    TooMany,
}

impl<'c, 'a> DatabaseCalls<'c, 'a> {
    /// The database functions as the current statement of `file_context` sees them.
    fn of(file_context: &'c AnalysedFileContext<'a>) -> Self {
        Self {
            file_context,
            catalog: file_context.catalog(),
            search_path: file_context.session().search_path(),
            read: Default::default(),
        }
    }

    /// Records that the decision reads the body of the function `id`.
    fn read(&self, id: i64) -> Read {
        let mut read = self.read.borrow_mut();
        if read.contains(&id) {
            return Read::Again;
        }
        if read.len() >= DATABASE_FUNCTION_BODIES_MAX {
            tracing::warn!(
                "stopped reading the bodies of database functions after {DATABASE_FUNCTION_BODIES_MAX} functions"
            );
            return Read::TooMany;
        }
        read.push(id);
        Read::First
    }
}

/// The transaction mode that a migration section starts in.
pub fn transaction_mode(section: &Unit) -> TransactionMode {
    if section.transaction {
        TransactionMode::Transaction
    } else {
        TransactionMode::Autocommit
    }
}

/// Statements that run together: those before the first section marker, then each section.
struct MigrationUnit<'a> {
    section: Option<&'a Unit>,
    /// The indices of the statements.
    stmts: Range<usize>,
    start: TextSize,
    /// The last unit ends at the end of all text, so that it contains the end of the file.
    end: TextSize,
}

fn migration_units<'a>(
    stmts: &[AnalysableStatement],
    sections: &'a [Unit],
) -> Vec<MigrationUnit<'a>> {
    let end_of_text = TextSize::from(u32::MAX);
    let before_sections = sections
        .first()
        .map_or(end_of_text, |section| section.range.start());
    let units = std::iter::once((None, TextSize::from(0), before_sections)).chain(
        sections.iter().enumerate().map(|(i, section)| {
            let end = if i + 1 == sections.len() {
                end_of_text
            } else {
                section.range.end()
            };
            (Some(section), section.range.start(), end)
        }),
    );

    let mut first = 0;
    units
        .map(|(section, start, end)| {
            let last = first
                + stmts
                    .get(first..)
                    .unwrap_or_default()
                    .partition_point(|stmt| stmt.range.start() < end);
            let unit = MigrationUnit {
                section,
                stmts: first..last,
                start,
                end,
            };
            first = last;
            unit
        })
        .collect()
}

/// Whether a statement that doesn't parse may have changed the catalog. Queries, `COPY`,
/// maintenance, cursors, prepared statements, comments and privileges can't create, drop or
/// rename objects, unless they are `SELECT ... INTO` or `EXPLAIN ANALYZE CREATE TABLE AS`. For
/// anything else we can't tell.
fn may_change_catalog(sql: &str) -> bool {
    use pgls_query::protobuf::Token;
    let Ok(scan) = pgls_query::scan(sql) else {
        return true;
    };
    let mut tokens = scan
        .tokens
        .iter()
        .map(|token| token.token())
        .filter(|token| !matches!(token, Token::SqlComment | Token::CComment | Token::Ascii40));
    match tokens.next() {
        Some(
            Token::Insert
            | Token::Update
            | Token::DeleteP
            | Token::Merge
            | Token::Copy
            | Token::Analyse
            | Token::Analyze
            | Token::Vacuum
            | Token::Reindex
            | Token::Cluster
            | Token::Checkpoint
            | Token::LockP
            | Token::Listen
            | Token::Notify
            | Token::Unlisten
            | Token::Show
            | Token::Declare
            | Token::Fetch
            | Token::Move
            | Token::Close
            | Token::Prepare
            | Token::Execute
            | Token::Deallocate
            | Token::Comment
            | Token::Grant
            | Token::Revoke,
        ) => false,
        Some(Token::Select | Token::With | Token::Values | Token::Table | Token::Explain) => {
            tokens.any(|token| matches!(token, Token::Into | Token::Create))
        }
        _ => true,
    }
}

/// Whether the statement only reads or writes rows, without changing the catalog or the
/// session. `TRUNCATE` removes the rows of tables, and the catalog keeps the same objects
/// ([`ExecuteTruncate`]).
///
/// [`ExecuteTruncate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L1870
pub fn is_plain_query(root: &pgls_query::NodeEnum) -> bool {
    use pgls_query::NodeEnum;
    match root {
        NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_none(),
        NodeEnum::InsertStmt(_)
        | NodeEnum::UpdateStmt(_)
        | NodeEnum::DeleteStmt(_)
        | NodeEnum::MergeStmt(_)
        | NodeEnum::TruncateStmt(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use pgls_test_utils::scaling::{CpuTime, LinearTime};
    use pgls_text_size::{TextRange, TextSize};

    use super::{WalkParams, walk_statements};
    use crate::{AnalysableStatement, AnalysedFileContext, Direction, Unit, UnparsableStatement};

    /// How long a walk of the smaller file takes at least: with the default 3 ms, a file of
    /// statements that cost a few µs each has so few of them that their cost hides a scan of
    /// all statements per statement. A file of PL/pgSQL functions, which cost about 100 µs each
    /// in a debug build, only shows one at the nightly run's larger inputs.
    const CALIBRATED_TIME_MIN: Duration = Duration::from_millis(10);

    /// A file parsed for [`walk_statements`], once for all walks of it.
    struct WalkedFile {
        stmts: Vec<AnalysableStatement>,
        unparsable: Vec<UnparsableStatement>,
        statement_ranges: Vec<TextRange>,
        sections: Vec<Unit>,
        end: TextSize,
        /// The database the walk starts from, none by default.
        catalog_base: Option<Arc<pgls_catalog::CatalogBase>>,
    }

    impl WalkedFile {
        /// The statements of `sql` in a section without a transaction, with the given queries.
        fn with_queries(sql: &str, queries: Vec<TextRange>) -> Self {
            let mut stmts = Vec::new();
            let mut unparsable = Vec::new();
            let mut roots = HashMap::new();
            let statement_ranges = pgls_statement_splitter::split(sql).ranges;
            for &range in &statement_ranges {
                let text = &sql[range];
                match Self::parse(&mut roots, text) {
                    Some(root) => stmts.push(AnalysableStatement::new(root, range).with_sql(text)),
                    None => unparsable.push(UnparsableStatement {
                        range,
                        sql: text.to_string(),
                    }),
                }
            }
            Self {
                stmts,
                unparsable,
                statement_ranges,
                sections: vec![Unit {
                    range: TextRange::up_to(TextSize::of(sql)),
                    direction: Direction::Up,
                    transaction: false,
                    queries,
                }],
                end: TextSize::of(sql),
                catalog_base: None,
            }
        }

        /// `sql`, with `body` as the body of the SQL function `create_and_insert`, which the
        /// first statement creates.
        fn with_function_body(sql: &str, body: &str) -> Self {
            let function = pgls_resolve::FunctionContext {
                function_name: "create_and_insert".to_string(),
                params: Vec::new(),
                plpgsql: None,
                volatility: None,
            };
            let mut stmts = Vec::new();
            let mut roots = HashMap::new();
            let statement_ranges = pgls_statement_splitter::split(sql).ranges;
            for (i, &range) in statement_ranges.iter().enumerate() {
                let text = &sql[range];
                let root = Self::parse(&mut roots, text).unwrap();
                let stmt = AnalysableStatement::new(root, range).with_sql(text);
                // Compiled once, like the workspace's cache passes them.
                let plpgsql = stmt.plpgsql_body();
                stmts.push(stmt.with_plpgsql(plpgsql));
                if i == 0 {
                    for stmt in pgls_statement_splitter::split(body).ranges {
                        let root = pgls_query::parse(&body[stmt]).unwrap().into_root().unwrap();
                        stmts.push(
                            AnalysableStatement::new(root, range)
                                .with_sql(&body[stmt])
                                .with_function(Some(function.clone())),
                        );
                    }
                }
            }
            Self {
                stmts,
                unparsable: Vec::new(),
                statement_ranges,
                sections: Vec::new(),
                end: TextSize::of(sql),
                catalog_base: None,
            }
        }

        /// The tree of `text`, or `None` if it doesn't parse, parsed once per text and shared
        /// like the workspace's cache shares them: the files of the linear time checks repeat
        /// their statements, and parsing takes far longer than walking them.
        fn parse<'s>(
            roots: &mut HashMap<&'s str, Option<Arc<pgls_query::NodeEnum>>>,
            text: &'s str,
        ) -> Option<Arc<pgls_query::NodeEnum>> {
            roots
                .entry(text)
                .or_insert_with(|| {
                    pgls_query::parse(text)
                        .ok()
                        .and_then(|parsed| parsed.into_root())
                        .map(Arc::new)
                })
                .clone()
        }

        /// Each statement that parses with whether it runs in an implicit transaction block,
        /// and how long the walk took by [`CpuTime`].
        fn implicit_blocks(&self) -> (Vec<(String, bool)>, Duration) {
            let mut visited = Vec::new();
            let elapsed = self.walk(|stmt, file_context| {
                visited.push((
                    stmt.sql.clone().unwrap_or_default(),
                    file_context.session().in_implicit_block(),
                ))
            });
            (visited, elapsed)
        }

        /// Whether the catalog is tainted before each statement that runs, and how long the walk
        /// took by [`CpuTime`].
        fn tainted(&self) -> (Vec<bool>, Duration) {
            let mut tainted = Vec::new();
            let elapsed = self.walk(|stmt, file_context| {
                if stmt.function.is_none() {
                    tainted.push(file_context.catalog().is_tainted());
                }
            });
            (tainted, elapsed)
        }

        /// The file on the database `catalog_base`.
        fn on(self, catalog_base: Arc<pgls_catalog::CatalogBase>) -> Self {
            Self {
                catalog_base: Some(catalog_base),
                ..self
            }
        }

        /// Walks the file, and returns how long the walk took by [`CpuTime`].
        fn walk(&self, visit: impl FnMut(&AnalysableStatement, &AnalysedFileContext)) -> Duration {
            let start = CpuTime::now();
            walk_statements(
                WalkParams {
                    stmts: &self.stmts,
                    unparsable: &self.unparsable,
                    statement_ranges: &self.statement_ranges,
                    catalog_base: self.catalog_base.clone(),
                    search_path: &[],
                    sections: &self.sections,
                    end: self.end,
                    best_effort: false,
                    from: None,
                    checkpoints: &[],
                    resolve: Default::default(),
                    should_stop: &|| false,
                },
                visit,
            );
            start.elapsed()
        }
    }

    #[test]
    fn queries_with_several_statements_run_in_implicit_blocks() {
        let sql = "select 1; select 2; select 3; selec 4; select 5; select 6;";
        let query = |from: &str, to: &str| {
            TextRange::new(
                TextSize::try_from(sql.find(from).unwrap()).unwrap(),
                TextSize::try_from(sql.find(to).unwrap() + to.len()).unwrap(),
            )
        };
        let (visited, _) = WalkedFile::with_queries(
            sql,
            vec![
                query("select 1", "select 2;"),
                // A single statement, and one with a statement that doesn't parse.
                query("select 3", "select 3;"),
                query("selec 4", "select 5;"),
            ],
        )
        .implicit_blocks();
        assert_eq!(
            visited,
            [
                ("select 1;".to_string(), true),
                ("select 2;".to_string(), true),
                ("select 3;".to_string(), false),
                ("select 5;".to_string(), true),
                ("select 6;".to_string(), false),
            ]
        );
    }

    /// Walks the statements of `sql` without a database. `visit` gets each statement with the
    /// file context before it. Returns the catalog after the statements.
    fn walk_file(
        sql: &str,
        visit: impl FnMut(&AnalysableStatement, &crate::AnalysedFileContext),
    ) -> pgls_catalog::Catalog {
        walk_file_on(None, sql, visit)
    }

    /// [`walk_file`] on the database `catalog_base`.
    fn walk_file_on(
        catalog_base: Option<std::sync::Arc<pgls_catalog::CatalogBase>>,
        sql: &str,
        mut visit: impl FnMut(&AnalysableStatement, &crate::AnalysedFileContext),
    ) -> pgls_catalog::Catalog {
        let statement_ranges = pgls_statement_splitter::split(sql).ranges;
        let stmts: Vec<_> = statement_ranges
            .iter()
            .flat_map(|&range| {
                let text = &sql[range];
                let root = pgls_query::parse(text).unwrap().into_root().unwrap();
                let body = AnalysableStatement::function_body(&root, text, range);
                std::iter::once(AnalysableStatement::new(root, range).with_sql(text)).chain(body)
            })
            .collect();
        walk_statements(
            WalkParams {
                stmts: &stmts,
                unparsable: &[],
                statement_ranges: &statement_ranges,
                catalog_base,
                search_path: &["public".into()],
                sections: &[],
                end: TextSize::of(sql),
                best_effort: false,
                from: None,
                checkpoints: &[],
                resolve: Default::default(),
                should_stop: &|| false,
            },
            |stmt, file_context| visit(stmt, file_context),
        )
        .catalog
    }

    /// A walk resumed from a checkpoint with all statements visits those from the checkpoint on
    /// like a walk from the start: with the same catalog and session, and the statements before
    /// the checkpoint before them. What looks at the statements after the current one records
    /// it.
    #[test]
    fn a_resumed_walk_sees_the_statements_before_it() {
        let sql = "create table t (a int);\nbegin;\nselec 1;\nalter table t add column b int;\nselect b from t;\ncommit;\nselect a from t;";
        let statement_ranges = pgls_statement_splitter::split(sql).ranges;
        let mut stmts = Vec::new();
        let mut unparsable = Vec::new();
        for &range in &statement_ranges {
            let text = &sql[range];
            match pgls_query::parse(text)
                .ok()
                .and_then(|parsed| parsed.into_root())
            {
                Some(root) => stmts.push(AnalysableStatement::new(root, range).with_sql(text)),
                None => unparsable.push(UnparsableStatement {
                    range,
                    sql: text.to_string(),
                }),
            }
        }
        let at = TextSize::try_from(sql.find("alter table").unwrap()).unwrap();
        type Seen = (String, usize, bool, Option<bool>);
        let walk = |from: Option<super::WalkState>, seen: &mut Vec<Seen>| {
            walk_statements(
                WalkParams {
                    stmts: &stmts,
                    unparsable: &unparsable,
                    statement_ranges: &statement_ranges,
                    catalog_base: None,
                    search_path: &["public".into()],
                    sections: &[],
                    end: TextSize::of(sql),
                    best_effort: false,
                    from,
                    checkpoints: &[at],
                    resolve: Default::default(),
                    should_stop: &|| false,
                },
                |stmt, file_context| {
                    if stmt
                        .sql
                        .as_deref()
                        .is_some_and(|sql| sql.contains("b from"))
                    {
                        assert!(!file_context.later_stmts().is_empty());
                    }
                    seen.push((
                        stmt.sql.clone().unwrap_or_default(),
                        file_context.previous_stmts().len(),
                        file_context.catalog().is_tainted(),
                        file_context.session().in_transaction(),
                    ));
                },
            )
        };
        let mut full = Vec::new();
        let mut full_walk = walk(None, &mut full);
        let checkpoint = full_walk.checkpoints.pop().unwrap();
        assert_eq!(checkpoint.at(), at);
        let mut resumed = Vec::new();
        let resumed_walk = walk(Some(checkpoint), &mut resumed);
        let looked_ahead_at = TextSize::try_from(sql.find("select b").unwrap()).unwrap();
        for walk in [&full_walk, &resumed_walk] {
            let [(at, lookahead)] = walk.looked_ahead.as_slice() else {
                panic!("one statement looked ahead: {:?}", walk.looked_ahead);
            };
            assert_eq!(*at, looked_ahead_at);
            assert!(lookahead.later_statements);
        }
        assert_eq!(resumed.as_slice(), &full[2..]);
        assert_eq!(
            resumed
                .first()
                .map(|(sql, previous, tainted, transaction)| (
                    sql.as_str(),
                    *previous,
                    *tainted,
                    *transaction
                )),
            Some(("alter table t add column b int;", 2, true, Some(true)))
        );
    }

    /// A state before the first section doesn't fit a section that starts at the same offset,
    /// as after an edit that removes the statements before the marker of the first section:
    /// the statement after it runs in the section's transaction.
    #[test]
    fn a_state_before_the_sections_does_not_fit_a_section_at_its_offset() {
        let sql = "vacuum a;";
        let range = TextRange::up_to(TextSize::of(sql));
        let stmts = [AnalysableStatement::new(
            pgls_query::parse(sql)
                .ok()
                .and_then(|parsed| parsed.into_root())
                .unwrap(),
            range,
        )
        .with_sql(sql)];
        let at = TextSize::from(0);
        let state = walk_statements(
            WalkParams {
                stmts: &stmts,
                unparsable: &[],
                statement_ranges: &[range],
                catalog_base: None,
                search_path: &["public".into()],
                sections: &[],
                end: TextSize::of(sql),
                best_effort: false,
                from: None,
                checkpoints: &[at],
                resolve: Default::default(),
                should_stop: &|| false,
            },
            |_, _| {},
        )
        .checkpoints
        .pop()
        .unwrap();
        assert_eq!(state.at(), at);
        assert!(state.fits(&[]));
        let section = Unit {
            range,
            direction: Direction::Up,
            transaction: true,
            queries: Vec::new(),
        };
        assert!(!state.fits(&[section]));
    }

    #[test]
    fn relations_from_queries_get_the_columns_of_the_resolution() {
        let columns = |catalog: &pgls_catalog::Catalog, name: &str| {
            catalog
                .relation(None, name, &["public".into()])
                .found()
                .and_then(|relation| relation.columns)
                .map(|columns| columns.into_iter().map(|c| c.name).collect::<Vec<_>>())
        };
        let catalog = walk_file(
            "create table t (a int, b text); \
             create view v as select a, b as c, 'x' as d from t; \
             create table s as select * from v; \
             select c into u from s;",
            |_, _| {},
        );
        assert_eq!(columns(&catalog, "v").unwrap(), ["a", "c", "d"]);
        assert_eq!(columns(&catalog, "s").unwrap(), ["a", "c", "d"]);
        assert_eq!(columns(&catalog, "u").unwrap(), ["c"]);
    }

    #[test]
    fn a_statement_is_resolved_once() {
        // The resolution that `visit` asks for is the one the catalog gets the columns from.
        let mut outputs = Vec::new();
        walk_file(
            "create table t (a int); create view v as select a from t;",
            |stmt, file_context| {
                let first = file_context.resolution(stmt);
                let second = file_context.resolution(stmt);
                assert!(std::ptr::eq(first, second));
                outputs.push(first.output.is_some());
            },
        );
        assert_eq!(outputs, [false, true]);
    }

    #[test]
    fn plpgsql_bodies_see_their_own_changes_but_not_the_file() {
        let sql = "create function f(n int) returns void language plpgsql as $$
begin
  if n > 0 then
    create temp table scratch (a int);
  end if;
  insert into scratch values (n);
end $$;
select * from scratch;";
        let mut seen = Vec::new();
        let catalog = walk_file(sql, |stmt, file_context| {
            let scratch = file_context
                .catalog()
                .relation(None, "scratch", &["public".into()])
                .found()
                .is_some();
            seen.push((stmt.sql.clone().unwrap(), stmt.is_plpgsql(), scratch));
        });
        let seen: Vec<_> = seen
            .iter()
            .map(|(sql, plpgsql, scratch)| (sql.lines().next().unwrap(), *plpgsql, *scratch))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "create function f(n int) returns void language plpgsql as $$",
                    false,
                    false
                ),
                ("SELECT n > 0", true, false),
                ("create temp table scratch (a int)", true, false),
                ("insert into scratch values (n)", true, true),
                ("select * from scratch;", false, false),
            ]
        );
        assert!(
            catalog
                .relation(None, "scratch", &["public".into()])
                .found()
                .is_none()
        );
    }

    #[test]
    fn do_bodies_see_the_catalog_from_before_the_do() {
        let sql = "do $$
begin
  create temp table scratch (a int);
  insert into scratch values (1);
end $$;
select 1;";
        let mut seen = Vec::new();
        walk_file(sql, |stmt, file_context| {
            let catalog = file_context.catalog();
            let scratch = catalog
                .relation(None, "scratch", &["public".into()])
                .found()
                .is_some();
            seen.push((
                stmt.sql.clone().unwrap(),
                file_context.in_do_block(),
                catalog.is_tainted(),
                scratch,
            ));
        });
        let seen: Vec<_> = seen
            .iter()
            .map(|(sql, in_do_block, tainted, scratch)| {
                (
                    sql.lines().next().unwrap(),
                    *in_do_block,
                    *tainted,
                    *scratch,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("do $$", false, false, false),
                ("create temp table scratch (a int)", true, false, false),
                ("insert into scratch values (1)", true, false, true),
                ("select 1;", false, true, false),
            ]
        );
    }

    #[test]
    fn do_blocks_that_only_change_rows_dont_taint_the_catalog() {
        let sql = "do $$ begin insert into missing_a values (1); end $$;
do $$ begin insert into missing_b values (1); end $$;
select * from missing_c;";
        let mut seen = Vec::new();
        walk_file_on(
            Some(std::sync::Arc::new(pgls_catalog::CatalogBase::empty())),
            sql,
            |stmt, file_context| {
                seen.push((
                    stmt.sql.clone().unwrap(),
                    file_context.catalog().is_tainted(),
                    !file_context.resolution(stmt).findings.is_empty(),
                ));
            },
        );
        let seen: Vec<_> = seen
            .iter()
            .map(|(sql, tainted, findings)| (sql.as_str(), *tainted, *findings))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "do $$ begin insert into missing_a values (1); end $$;",
                    false,
                    false
                ),
                ("insert into missing_a values (1)", false, true),
                (
                    "do $$ begin insert into missing_b values (1); end $$;",
                    false,
                    false
                ),
                ("insert into missing_b values (1)", false, true),
                ("select * from missing_c;", false, true),
            ]
        );
    }

    #[test]
    fn do_blocks_that_may_change_the_catalog_taint_it() {
        let tainted = |do_block: &str| {
            let sql = format!(
                "create function create_and_insert() returns void language sql as 'body';
                {do_block}; select 1;"
            );
            WalkedFile::with_function_body(&sql, "create table ddl_test (f1 int);")
                .tainted()
                .0
        };
        let plpgsql = |body: &str| tainted(&format!("do $$ declare t text; begin {body} end $$"));
        assert_eq!(plpgsql("create table t (a int);"), [false, false, true]);
        assert_eq!(
            plpgsql("execute 'create table t (a int)';"),
            [false, false, true]
        );
        assert_eq!(plpgsql("execute 'drop table ' || t;"), [false, false, true]);
        assert_eq!(
            plpgsql("perform create_and_insert();"),
            [false, false, true]
        );
        assert_eq!(
            plpgsql("insert into t values (1); execute 'select 1'; perform 1;"),
            [false, false, false]
        );
        // Postgres rejects the body before it runs any of it.
        assert_eq!(
            plpgsql("create table t (a int); return 1;"),
            [false, false, false]
        );
        assert_eq!(
            tainted("do language plpython3u $$pass$$"),
            [false, false, true]
        );
    }

    #[test]
    fn dynamic_sql_of_variables_taints_the_catalog_if_its_value_may_change_it() {
        let in_do_block = |body: &str| {
            let sql = format!("do $$ declare sql text; begin {body} end $$; select 1;");
            WalkedFile::with_function_body(&sql, "").tainted().0
        };
        let in_function = |body: &str| {
            let sql = format!(
                "create function f() returns void language plpgsql as $$declare sql text; begin {body} end$$;
                select f(); select 1;"
            );
            WalkedFile::with_function_body(&sql, "").tainted().0
        };
        let data_only = "sql := 'insert into t values (1)'; execute sql;";
        let ddl = "sql := 'create table t (a int)'; execute sql;";
        let untraced =
            "sql := 'select 1'; if random() > 0.5 then sql := 'drop table t'; end if; execute sql;";
        assert_eq!(in_do_block(data_only), [false, false]);
        assert_eq!(in_do_block(ddl), [false, true]);
        assert_eq!(in_do_block(untraced), [false, true]);
        assert_eq!(in_function(data_only), [false, false, false]);
        assert_eq!(in_function(ddl), [false, false, true]);
        assert_eq!(in_function(untraced), [false, false, true]);
    }

    #[test]
    fn do_blocks_are_looked_at_in_linear_time() {
        LinearTime::new(
            "walking DO blocks",
            |statements| {
                let sql = format!(
                    "create function create_and_insert() returns void language sql as 'body';\n{}",
                    "do $$ declare x int; begin insert into t values (1); x := x + 1; end $$;\n"
                        .repeat(statements)
                );
                WalkedFile::with_function_body(&sql, "create table ddl_test (f1 int);")
            },
            |file| {
                let (tainted, elapsed) = file.tainted();
                assert!(tainted.iter().all(|tainted| !tainted));
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .assert();
    }

    /// A statement that is nested too deeply to be read leaves the catalog as it is if it is a
    /// query, and taints it if it may change it.
    #[test]
    fn deeply_nested_statements_taint_the_catalog_if_they_may_change_it() {
        let query = format!("select a{} from t", " || a".repeat(60));
        for (statement, taints) in [
            (query.clone(), false),
            (format!("insert into t {query}"), false),
            (format!("create view v as {query}"), true),
            (format!("create table u as {query}"), true),
        ] {
            assert_eq!(
                pgls_query::parse(&statement).unwrap_err(),
                pgls_query::Error::TooDeep
            );
            let sql = format!("select 1; {statement}; select 2;");
            let (tainted, _) = WalkedFile::with_queries(&sql, Vec::new()).tainted();
            assert_eq!(tainted, [false, taints], "{statement}");
        }
    }

    #[test]
    fn calls_to_functions_whose_body_changes_the_catalog_taint_it() {
        let sql = "create function create_and_insert() returns void language sql as 'body';
            select 1; select create_and_insert(); select 2;";
        let (tainted, _) = WalkedFile::with_function_body(
            sql,
            "create table ddl_test (f1 int); insert into ddl_test values (1);",
        )
        .tainted();
        assert_eq!(tainted, [false, false, false, true]);

        let (tainted, _) =
            WalkedFile::with_function_body(sql, "insert into ddl_test values (1);").tainted();
        assert_eq!(tainted, [false, false, false, false]);
    }

    #[test]
    fn calls_to_functions_in_other_languages_taint_the_catalog() {
        let tainted = |function: &str| {
            let sql = format!("{function};\nselect 1; select f(); select 2;");
            WalkedFile::with_function_body(&sql, "").tainted().0
        };
        let plpgsql = |body: &str| {
            tainted(&format!(
                "create function f() returns void language plpgsql as $$begin {body} end$$"
            ))
        };
        assert_eq!(
            plpgsql("create table t (a int);"),
            [false, false, false, true]
        );
        assert_eq!(
            plpgsql("execute 'drop table t';"),
            [false, false, false, true]
        );
        assert_eq!(
            plpgsql("insert into t values (1);"),
            [false, false, false, false]
        );
        assert_eq!(plpgsql("truncate t;"), [false, false, false, false]);
        // Postgres rejects the body, so the function doesn't exist (42804), unless it doesn't
        // compile bodies.
        assert_eq!(
            plpgsql("create table t (a int); return 1;"),
            [false, false, false, false]
        );
        assert_eq!(
            tainted(
                "set check_function_bodies = off;
                create function f() returns void language plpgsql as $$begin
                  create table t (a int); return 1;
                end$$"
            )[1..],
            [false, false, false, true]
        );
        // libpg_query can't compile the body without the catalog, but Postgres can.
        assert_eq!(
            tainted(
                "create function f() returns void language plpgsql as $$
                declare x my_type[];
                begin create table t (a int); end$$"
            ),
            [false, false, false, true]
        );
        assert_eq!(
            tainted("create function f() returns void language plpython3u as 'pass'"),
            [false, false, false, true]
        );
        assert_eq!(
            tainted("create procedure f() language plpython3u as 'pass'"),
            [false, false, false, false]
        );
        assert_eq!(
            tainted("create function f(int) returns int language internal as 'int4abs'"),
            [false, false, false, false]
        );

        // A PL/pgSQL function that calls a function of the file that changes the catalog.
        let sql = "create function create_and_insert() returns void language sql as 'body';
            create function f() returns void language plpgsql as $$begin
              perform create_and_insert();
            end$$;
            select f(); select 2;";
        let (tainted, _) =
            WalkedFile::with_function_body(sql, "create table ddl_test (f1 int);").tainted();
        assert_eq!(tainted, [false, false, false, true]);
    }

    /// The most functions of [`plpgsql_functions_are_looked_at_in_linear_time`]: each takes
    /// about 20 KB of parse tree, compiled body and text, so 2^18 take 5.5 GB. The nightly
    /// calibration doubled to 2^20 once, 20.8 GB on a runner with 16 GB, and the walk took 25.7
    /// times as long on 8 times the functions.
    const PLPGSQL_FUNCTIONS_MAX: usize = 1 << 18;

    #[test]
    fn plpgsql_functions_are_looked_at_in_linear_time() {
        LinearTime::new(
            "walking PL/pgSQL functions",
            |functions| {
                let sql = format!(
                    "create function create_and_insert() returns void language sql as 'body';\n{}",
                    (0..functions)
                        .map(|i| format!(
                            "create function f{i}(a int) returns int language plpgsql as $$
                    begin
                      insert into t values (a);
                      return a + 1;
                    end $$;\n"
                        ))
                        .collect::<String>()
                );
                WalkedFile::with_function_body(&sql, "create table ddl_test (f1 int);")
            },
            |file| {
                let (tainted, elapsed) = file.tainted();
                assert!(tainted.iter().all(|tainted| !tainted));
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .repeats_at_most(PLPGSQL_FUNCTIONS_MAX)
        .assert();
    }

    #[test]
    fn calls_to_functions_are_looked_up_in_linear_time() {
        LinearTime::new(
            "walking calls to functions",
            |statements| {
                let sql = format!(
                    "create function create_and_insert() returns void language sql as 'body';\n{}",
                    "select other_function(1, 2) from t where a = b;\n".repeat(statements)
                );
                WalkedFile::with_function_body(&sql, "create table ddl_test (f1 int);")
            },
            |file| {
                let (tainted, elapsed) = file.tainted();
                assert!(tainted.iter().all(|tainted| !tainted));
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .assert();
    }

    /// A database with a function for each of `functions`: its schema, name, language and
    /// definition.
    fn database_with(
        functions: &[(&str, &str, &str, Option<&str>)],
    ) -> Arc<pgls_catalog::CatalogBase> {
        database_of(
            functions
                .iter()
                .map(
                    |&(schema, name, language, definition)| pgls_catalog::Function {
                        schema: schema.into(),
                        name: name.into(),
                        language: language.into(),
                        definition: definition.map(Into::into),
                        ..Default::default()
                    },
                )
                .collect(),
        )
    }

    /// A database with `functions`, numbered from 1. They are volatile unless they say
    /// otherwise.
    fn database_of(mut functions: Vec<pgls_catalog::Function>) -> Arc<pgls_catalog::CatalogBase> {
        for (function, id) in functions.iter_mut().zip(1..) {
            function.id = id;
        }
        Arc::new(pgls_catalog::CatalogBase::new(Arc::new(
            pgls_catalog::Snapshot {
                functions,
                ..Default::default()
            },
        )))
    }

    /// Whether the catalog is tainted before each statement of `sql` that runs, on `database`.
    fn tainted_on(database: &Arc<pgls_catalog::CatalogBase>, sql: &str) -> Vec<bool> {
        let mut tainted = Vec::new();
        walk_file_on(Some(Arc::clone(database)), sql, |stmt, file_context| {
            if stmt.function.is_none() {
                tainted.push(file_context.catalog().is_tainted());
            }
        });
        tainted
    }

    fn plpgsql_function(name: &str, body: &str) -> String {
        format!(
            "create function public.{name}() returns void language plpgsql as $$begin {body} end$$"
        )
    }

    fn sql_function(name: &str, body: &str) -> String {
        format!("create function public.{name}() returns void language sql as $$ {body} $$")
    }

    #[test]
    fn calls_to_database_functions_that_change_the_catalog_taint_it() {
        let create_tables = plpgsql_function("create_tables", "create table t (a int);");
        let create_tables_sql = sql_function("create_tables_sql", "create table t (a int);");
        let calls_create_tables = sql_function("calls_create_tables", "select create_tables();");
        let dynamic = plpgsql_function("dynamic", "execute 'drop table t';");
        let log_row = plpgsql_function("log_row", "insert into t values (1);");
        let log_row_sql = sql_function("log_row_sql", "insert into t values (1);");
        let database = database_with(&[
            ("public", "create_tables", "plpgsql", Some(&create_tables)),
            (
                "public",
                "create_tables_sql",
                "sql",
                Some(&create_tables_sql),
            ),
            (
                "public",
                "calls_create_tables",
                "sql",
                Some(&calls_create_tables),
            ),
            ("public", "dynamic", "plpgsql", Some(&dynamic)),
            ("public", "log_row", "plpgsql", Some(&log_row)),
            ("public", "log_row_sql", "sql", Some(&log_row_sql)),
            (
                "public",
                "py",
                "plpython3u",
                Some("create function public.py() returns void language plpython3u as 'pass'"),
            ),
            (
                "extensions",
                "uuid_generate_v4",
                "c",
                Some(
                    "create function extensions.uuid_generate_v4() returns uuid language c as '$libdir/uuid-ossp', 'uuid_generate_v4'",
                ),
            ),
            ("pg_catalog", "now", "internal", None),
            (
                "pg_catalog",
                "pg_sleep",
                "c",
                Some(
                    "create function pg_catalog.pg_sleep(float8) returns void language c as 'pg_sleep'",
                ),
            ),
        ]);
        let tainted = |call: &str| tainted_on(&database, &format!("select 1; {call}; select 2;"));
        for call in [
            "select create_tables()",
            "select public.create_tables()",
            "select create_tables_sql()",
            "select calls_create_tables()",
            "select dynamic()",
            "select py()",
            "select extensions.uuid_generate_v4()",
            "do $$ begin perform create_tables(); end $$",
            "do $$ declare x int; begin x := create_tables(); end $$",
        ] {
            assert_eq!(tainted(call), [false, false, true], "{call}");
        }
        for call in [
            "select log_row()",
            "select log_row_sql()",
            "select now()",
            "select pg_sleep(1)",
            // Not on the search path, and not a function of the database.
            "select uuid_generate_v4()",
            "select missing()",
            "select other.create_tables()",
            "do $$ begin perform log_row(); end $$",
        ] {
            assert_eq!(tainted(call), [false, false, false], "{call}");
        }

        // A function of the file that calls a database function that changes the catalog.
        assert_eq!(
            tainted_on(
                &database,
                "create function f() returns void language plpgsql as $$begin perform create_tables(); end$$;
                select f(); select 1;"
            ),
            [false, false, true]
        );
    }

    #[test]
    fn only_calls_that_run_taint_the_catalog() {
        let database = database_with(&[(
            "extensions",
            "uuid_generate_v4",
            "c",
            Some(
                "create function extensions.uuid_generate_v4() returns uuid language c as '$libdir/uuid-ossp', 'uuid_generate_v4'",
            ),
        )]);
        let tainted = |sql: &str| tainted_on(&database, &format!("select 1; {sql}; select 2;"));
        for stored in [
            "create table t (id uuid default extensions.uuid_generate_v4())",
            "create table t (id uuid, check (id <> extensions.uuid_generate_v4()))",
            "create view v as select extensions.uuid_generate_v4()",
            "create function f() returns uuid language sql return extensions.uuid_generate_v4()",
            "alter table t alter column id set default extensions.uuid_generate_v4()",
            "create policy p on t using (id = extensions.uuid_generate_v4())",
        ] {
            assert_eq!(tainted(stored), [false, false, false], "{stored}");
        }
        // Postgres rewrites the table with the volatile default, so it may run.
        for runs in [
            "select extensions.uuid_generate_v4()",
            "insert into t values (extensions.uuid_generate_v4())",
            "alter table t add column id2 uuid default extensions.uuid_generate_v4()",
        ] {
            assert_eq!(tainted(runs), [false, false, true], "{runs}");
        }
    }

    #[test]
    fn calls_to_non_volatile_database_functions_dont_taint_the_catalog() {
        // Postgres rejects the `CREATE TABLE` of a stable function when the function runs.
        let stable_ddl = plpgsql_function("stable_ddl", "create table t (a int);");
        let database = database_of(vec![
            pgls_catalog::Function {
                schema: "public".into(),
                name: "stable_ddl".into(),
                language: "plpgsql".into(),
                definition: Some(stable_ddl),
                behavior: pgls_catalog::Behavior::Stable,
                ..Default::default()
            },
            pgls_catalog::Function {
                schema: "extensions".into(),
                name: "digest".into(),
                language: "c".into(),
                behavior: pgls_catalog::Behavior::Immutable,
                ..Default::default()
            },
        ]);
        for call in [
            "select stable_ddl()",
            "select extensions.digest('a', 'sha256')",
        ] {
            assert_eq!(
                tainted_on(&database, &format!("select 1; {call}; select 2;")),
                [false, false, false],
                "{call}"
            );
        }
    }

    #[test]
    fn calls_of_database_functions_see_the_functions_of_the_file() {
        // `wrapper` calls `helper`, which the file replaces with a function that creates a
        // table: the second call of `wrapper` may change the catalog, though the first didn't.
        let wrapper = plpgsql_function("wrapper", "perform helper();");
        let helper = plpgsql_function("helper", "insert into t values (1);");
        let database = database_with(&[
            ("public", "wrapper", "plpgsql", Some(&wrapper)),
            ("public", "helper", "plpgsql", Some(&helper)),
        ]);
        assert_eq!(
            tainted_on(
                &database,
                "select wrapper();
                create or replace function helper() returns void language plpgsql as $$begin create table t2 (a int); end$$;
                select wrapper(); select 1;"
            ),
            [false, false, false, true]
        );
    }

    #[test]
    fn calls_between_database_functions_are_read_once() {
        // `a` and `b` call each other, and each calls `log_row`, which only changes rows.
        let a = plpgsql_function("a", "perform b(); perform log_row();");
        let b = plpgsql_function("b", "perform a(); perform log_row();");
        let log_row = plpgsql_function("log_row", "insert into t values (1);");
        let database = database_with(&[
            ("public", "a", "plpgsql", Some(&a)),
            ("public", "b", "plpgsql", Some(&b)),
            ("public", "log_row", "plpgsql", Some(&log_row)),
        ]);
        assert_eq!(
            tainted_on(&database, "select a(); select 1;"),
            [false, false]
        );

        // A chain of calls longer than the bodies the walk reads may change the catalog.
        let chain: Vec<String> = (0..super::DATABASE_FUNCTION_BODIES_MAX + 1)
            .map(|i| plpgsql_function(&format!("f{i}"), &format!("perform f{}();", i + 1)))
            .collect();
        let names: Vec<String> = (0..chain.len()).map(|i| format!("f{i}")).collect();
        let functions: Vec<_> = names
            .iter()
            .zip(&chain)
            .map(|(name, definition)| {
                (
                    "public",
                    name.as_str(),
                    "plpgsql",
                    Some(definition.as_str()),
                )
            })
            .collect();
        assert_eq!(
            tainted_on(&database_with(&functions), "select f0(); select 1;"),
            [false, true]
        );
    }

    #[test]
    fn calls_to_database_functions_are_decided_in_linear_time() {
        let log_row = plpgsql_function(
            "log_row",
            "insert into t values (1); update t set a = a + 1 where a > 0;",
        );
        let database = database_with(&[
            ("public", "log_row", "plpgsql", Some(&log_row)),
            ("pg_catalog", "now", "internal", None),
        ]);
        // Each call looks up `log_row`, whose body the walk reads once.
        LinearTime::new(
            "walking calls to database functions",
            |statements| {
                let sql = "select public.log_row(), now() from t where a = b;\n".repeat(statements);
                WalkedFile::with_queries(&sql, Vec::new()).on(Arc::clone(&database))
            },
            |file| {
                let (tainted, elapsed) = file.tainted();
                assert!(tainted.iter().all(|tainted| !tainted));
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .assert();
    }

    #[test]
    fn many_queries_are_walked_in_linear_time() {
        // Two statements per query, like goose `StatementBegin` blocks. Looking up the
        // statements of each query among all statements took seconds.
        LinearTime::new(
            "walking queries",
            |queries| {
                let sql = "select 1; select 2;\n".repeat(queries);
                let blocks = (0..queries)
                    .map(|i| TextRange::at(TextSize::try_from(i * 20).unwrap(), 19.into()))
                    .collect();
                WalkedFile::with_queries(&sql, blocks)
            },
            |file| {
                let (visited, elapsed) = file.implicit_blocks();
                assert!(visited.iter().all(|(_, in_block)| *in_block));
                elapsed
            },
        )
        .calibrated_to(CALIBRATED_TIME_MIN)
        .assert();
    }
}
