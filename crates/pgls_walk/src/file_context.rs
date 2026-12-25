//! What a statement sees of the file: the catalog and the session after the statements before it.

use std::cell::{OnceCell, RefCell};
use std::sync::Arc;

use pgls_catalog::{
    Catalog, Lookup, RelationInfo, Session, Trigger, TriggerAffected, TypeInfo, TypeKind,
};
use pgls_query::{
    NodeEnum, QualifiedName,
    protobuf::{AlterTableType, CreateTrigStmt, DropStmt, ObjectType},
};
use pgls_query_ext::function_body::EmbeddedKind;
use pgls_resolve::{FunctionContext, Resolution, ResolveParams, TransitionTable, resolve};
use pgls_text_size::TextSize;

use crate::{AnalysableStatement, is_plain_query, walk::DatabaseFunctionBody};

/// What the resolution of each statement collects, besides its findings and output.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveOptions {
    /// Of which statements to collect the [`Resolution::references`].
    pub collect_references: CollectReferences,
    /// Whether to collect the [`Resolution::lookups`].
    pub collect_lookups: bool,
}

/// Of which statements the resolution collects the [`Resolution::references`]. Ordered from
/// fewer to more, so that the options of several readers combine with `max`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum CollectReferences {
    #[default]
    None,
    /// The statements of function bodies, see [`AnalysableStatement::function`].
    InBodies,
    All,
}

impl CollectReferences {
    /// Whether to collect the references of a statement, which is in a function body if
    /// `in_body`.
    fn of(self, in_body: bool) -> bool {
        match self {
            Self::None => false,
            Self::InBodies => in_body,
            Self::All => true,
        }
    }
}

/// How many names [`Lookahead::looked_for`] keeps for a statement. A trigger function looks for a
/// few per trigger that runs it, so this is far more than it needs, unless hundreds of triggers
/// run it. A statement that looks for more counts as one that looks at all statements after it.
const LOOKED_FOR_MAX: usize = 256;

/// What the current statement looked at of the statements after it, since the last
/// [`AnalysedFileContext::take_lookahead`]. Lint keeps the diagnostics of the statements before
/// an edit only if the edit doesn't change it, see `pgls_analyser::AnalysisResult::lookahead`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lookahead {
    /// The statements after it, or anything that depends on them, like the end of the file or
    /// the number of its statements.
    pub later_statements: bool,
    /// Only whether the file has more than one statement, see
    /// [`AnalysedFileContext::in_transaction`].
    pub statement_count: bool,
    /// Only the statements after it that [`LookedFor::of_statement`] has one of these for, and
    /// the order they are in.
    pub looked_for: Vec<LookedFor>,
}

impl Lookahead {
    pub fn any(&self) -> bool {
        self.later_statements || self.statement_count || !self.looked_for.is_empty()
    }

    /// Adds what `other`, of the same top-level statement, looked at.
    ///
    /// Cost: O([`LOOKED_FOR_MAX`]) for each name of `other`.
    pub fn merge(&mut self, other: Lookahead) {
        self.later_statements |= other.later_statements;
        self.statement_count |= other.statement_count;
        for looked_for in other.looked_for {
            self.look_for(looked_for);
        }
    }

    fn look_for(&mut self, looked_for: LookedFor) {
        if self.later_statements || self.looked_for.contains(&looked_for) {
            return;
        }
        if self.looked_for.len() >= LOOKED_FOR_MAX {
            tracing::debug!(
                "a statement looks for more than {LOOKED_FOR_MAX} names in the statements after it"
            );
            self.later_statements = true;
            self.looked_for = Vec::new();
            return;
        }
        self.looked_for.push(looked_for);
    }
}

/// What a statement looks for in the statements after it. A change of statements that have none of
/// what it looked for, see [`Self::of_statement`], doesn't change what it found. Names are without
/// their schema.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LookedFor {
    /// The statements that create, alter, rename, move or drop a function of the name, see
    /// [`AnalysedFileContext::later_function_stmts`].
    Function(String),
    /// The `DROP SCHEMA ... CASCADE` statements, see
    /// [`AnalysedFileContext::schema_drops_between`].
    SchemaDrops,
    /// The `CREATE TRIGGER` statements that execute a function of the name, see
    /// [`AnalysedFileContext::triggers_of`].
    TriggersOf(String),
    /// The statements that drop, replace or rename a trigger of the name, see [`changed_trigger`].
    Trigger(String),
    /// The statements that create, alter, rename, move or drop a relation of the name, see
    /// [`for_each_changed_relation`] and [`changed_table`].
    Relation(String),
}

impl LookedFor {
    /// What a statement before `stmt` finds `stmt` with. [`AnalysedFileContext`] looks the
    /// statements up with the same functions.
    ///
    /// Cost: O(objects that the statement names).
    pub fn of_statement(stmt: &NodeEnum) -> Vec<LookedFor> {
        let mut found: Vec<LookedFor> = function_names(stmt)
            .map(|name| Self::Function(name.to_owned()))
            .collect();
        if drops_schemas(stmt) {
            found.push(Self::SchemaDrops);
        }
        if let Some(function) = trigger_function(stmt) {
            found.push(Self::TriggersOf(function.to_owned()));
        }
        if let Some((trigger, _)) = changed_trigger(stmt) {
            found.push(Self::Trigger(trigger.to_owned()));
        }
        for object in 0..changed_tables(stmt) {
            if let Some((table, _)) = changed_table(stmt, object) {
                found.push(Self::Relation(table.to_owned()));
            }
        }
        for_each_changed_relation(stmt, |name| found.push(Self::Relation(name.to_owned())));
        found
    }
}

/// The functions that `stmt` creates, alters, renames, moves or drops
/// ([`NodeEnum::function_objects`]), without their schema.
fn function_names(stmt: &NodeEnum) -> impl Iterator<Item = &str> {
    let created = match stmt {
        NodeEnum::CreateFunctionStmt(create) => Some(create.funcname.as_slice()),
        _ => None,
    };
    created
        .into_iter()
        .chain(
            stmt.function_objects()
                .map(|object| object.objname.as_slice()),
        )
        .filter_map(|name| Some(QualifiedName::of(name)?.name))
}

/// Whether `stmt` is a `DROP SCHEMA ... CASCADE`.
fn drops_schemas(stmt: &NodeEnum) -> bool {
    matches!(stmt, NodeEnum::DropStmt(drop) if drop.cascaded_schemas().next().is_some())
}

/// The function that the trigger that `stmt` creates executes, without its schema.
fn trigger_function(stmt: &NodeEnum) -> Option<&str> {
    match stmt {
        NodeEnum::CreateTrigStmt(trigger) => Some(QualifiedName::of(&trigger.funcname)?.name),
        _ => None,
    }
}

/// The trigger that `stmt` drops or replaces, by name and with the name of its table, or renames,
/// by its old name and without a table. `None` if it does none of these.
fn changed_trigger(stmt: &NodeEnum) -> Option<(&str, Option<QualifiedName<'_>>)> {
    match stmt {
        NodeEnum::DropStmt(drop) => {
            let (trigger, table) = drop.triggers().next()?;
            Some((trigger, Some(table)))
        }
        NodeEnum::CreateTrigStmt(trigger) if trigger.replace => Some((
            &trigger.trigname,
            Some(QualifiedName::of_range_var(trigger.relation.as_ref()?)),
        )),
        NodeEnum::RenameStmt(rename) if rename.rename_type() == ObjectType::ObjectTrigger => {
            Some((&rename.subname, None))
        }
        _ => None,
    }
}

/// How many objects of `stmt` to ask [`changed_table`] for.
fn changed_tables(stmt: &NodeEnum) -> usize {
    match stmt {
        NodeEnum::DropStmt(drop) => drop.relations().count(),
        _ => 1,
    }
}

/// The relation that `stmt` drops as its `object`th one, by name and with its name, or renames or
/// moves to another schema, by its old name and without a name. `None` if it does neither.
fn changed_table(stmt: &NodeEnum, object: usize) -> Option<(&str, Option<QualifiedName<'_>>)> {
    match stmt {
        NodeEnum::DropStmt(drop) => {
            let table = drop.relations().nth(object)?;
            Some((table.name, Some(table)))
        }
        NodeEnum::RenameStmt(rename) if rename.rename_type().is_relation() => {
            Some((&rename.relation.as_ref()?.relname, None))
        }
        NodeEnum::AlterObjectSchemaStmt(alter) if alter.object_type().is_relation() => {
            Some((&alter.relation.as_ref()?.relname, None))
        }
        _ => None,
    }
}

/// Calls `f` with the name, without its schema, of each relation that `stmt` creates, alters,
/// renames or drops, see [`AnalysedFileContext::later_relation_changes`]. For a drop, with every
/// name in it, also those of schemas and other objects.
fn for_each_changed_relation<'a>(stmt: &'a NodeEnum, mut f: impl FnMut(&'a str)) {
    let relation = match stmt {
        NodeEnum::CreateStmt(create) => create.relation.as_ref(),
        NodeEnum::AlterTableStmt(alter) => alter.relation.as_ref(),
        NodeEnum::RenameStmt(rename) => rename.relation.as_ref(),
        NodeEnum::DropStmt(_) => {
            for node in stmt.iter() {
                if let pgls_query::NodeRef::String(string) = node {
                    f(&string.sval);
                }
            }
            None
        }
        _ => None,
    };
    if let Some(relation) = relation {
        f(&relation.relname);
    }
}

/// State of the file being analysed, as seen by the current statement.
///
/// In a file with migration sections, the file context is that of the current section.
pub struct AnalysedFileContext<'a> {
    /// Private, so that what reads the statements after the current one records it, see
    /// [`Lookahead`].
    stmts: &'a [&'a pgls_query::NodeEnum],
    pos: usize,
    /// The `CREATE FUNCTION` statements that the file runs, and those that alter, rename, move or
    /// drop a function ([`NodeEnum::function_objects`]), as the name of the function without its
    /// schema and the position of the statement, sorted, see [`Self::later_function_stmts`].
    function_stmts: Vec<(&'a str, usize)>,
    /// Whether each statement, by position, is one of a function body, which runs when the
    /// function is called, see [`Self::without_body_stmts`]. Empty if none is.
    in_body: Vec<bool>,
    /// The positions of the `DROP SCHEMA ... CASCADE` statements that the file runs, which drop
    /// the functions in the schemas too ([`DropStmt::cascaded_schemas`]), in order, see
    /// [`Self::schema_drops_between`].
    schema_drops: Vec<usize>,
    stmt_count: usize,
    catalog: Catalog,
    /// The catalog that the statements of a PL/pgSQL body see, once one of them changed it: the
    /// catalog of the file with the changes of the statements of the body before them, see
    /// [`Self::apply_body_statement`].
    body_catalog: Option<Catalog>,
    /// The function whose PL/pgSQL body the current statement is in, see [`Self::begin_body`].
    body: Option<BodyFunction>,
    /// The `DO` block that ran last, until the next statement that runs, and whether it changes
    /// the catalog: the statements of its body come after it, and see the catalog from before
    /// it, see [`Self::in_do_block`].
    do_block: Option<(&'a NodeEnum, bool)>,
    /// The catalog with the statements after the current one applied, once a statement of a
    /// PL/pgSQL body had a finding, see [`Self::resolution`].
    later_catalog: OnceCell<Catalog>,
    session: Session,
    /// Where each statement starts, and where the last statement ends, including the ones that
    /// don't parse.
    starts: Vec<TextSize>,
    end: Option<TextSize>,
    /// Whether the last statement ends with a semicolon.
    terminated: bool,
    resolve_options: ResolveOptions,
    /// The resolution of the current statement, once something asked for it.
    resolution: OnceCell<Resolution>,
    /// The statements that create, drop, replace or rename a trigger, and those that drop,
    /// rename or move a relation, once needed, see [`Self::triggers_of`].
    triggers: OnceCell<TriggerIndex>,
    /// The indices in `stmts` of the statements that may change a relation, once needed, see
    /// [`Self::later_relation_changes`].
    relation_changes: OnceCell<Vec<usize>>,
    /// What the body of each database function that a statement called says, by
    /// `pg_proc.oid`, sorted, see [`Self::database_function_body`].
    database_function_bodies: RefCell<Vec<(i64, Arc<DatabaseFunctionBody>)>>,
    /// See [`Self::take_lookahead`].
    lookahead: RefCell<Lookahead>,
}

impl<'a> AnalysedFileContext<'a> {
    /// Cost: a pass over the statements, and sorting the statements of functions by name.
    pub fn new(stmts: &'a [&'a pgls_query::NodeEnum], catalog: Catalog, session: Session) -> Self {
        let mut function_stmts: Vec<(&'a str, usize)> = stmts
            .iter()
            .enumerate()
            .flat_map(|(position, stmt)| function_names(stmt).map(move |name| (name, position)))
            .collect();
        function_stmts.sort_unstable();
        // A `DROP FUNCTION` may name the function twice, as overloads.
        function_stmts.dedup();
        let schema_drops = stmts
            .iter()
            .enumerate()
            .filter(|(_, stmt)| drops_schemas(stmt))
            .map(|(position, _)| position)
            .collect();
        Self {
            stmts,
            pos: 0,
            function_stmts,
            in_body: Vec::new(),
            schema_drops,
            stmt_count: stmts.len(),
            catalog,
            body_catalog: None,
            body: None,
            do_block: None,
            later_catalog: OnceCell::new(),
            session,
            starts: Vec::new(),
            end: None,
            terminated: true,
            resolve_options: ResolveOptions::default(),
            resolution: OnceCell::new(),
            triggers: OnceCell::new(),
            relation_changes: OnceCell::new(),
            database_function_bodies: RefCell::new(Vec::new()),
            lookahead: RefCell::default(),
        }
    }

    /// What the body of the database function `function` says, read when a statement first
    /// calls the function, see [`DatabaseFunctionBody::of`]. It only depends on the function's
    /// definition in the snapshot, so it holds for the whole file.
    ///
    /// Cost: a binary search, and [`DatabaseFunctionBody::of`] on the first call.
    pub(crate) fn database_function_body(
        &self,
        function: &pgls_catalog::Function,
    ) -> Arc<DatabaseFunctionBody> {
        let position = {
            let bodies = self.database_function_bodies.borrow();
            let position = bodies.partition_point(|(id, _)| *id < function.id);
            if let Some((_, body)) = bodies.get(position).filter(|(id, _)| *id == function.id) {
                return Arc::clone(body);
            }
            position
        };
        let body = Arc::new(DatabaseFunctionBody::of(function));
        self.database_function_bodies
            .borrow_mut()
            .insert(position, (function.id, Arc::clone(&body)));
        body
    }

    /// What was looked at of the statements after the current one since the last call, see
    /// [`Lookahead`]. The methods that read them, or what depends on them, record it.
    pub fn take_lookahead(&self) -> Lookahead {
        self.lookahead.take()
    }

    /// Records that the current statement looked at the statements after it.
    fn looks_ahead(&self) {
        self.lookahead.borrow_mut().later_statements = true;
    }

    /// Records that the current statement looked for `looked_for` in the statements after it, and
    /// that nothing else of them changes what it found.
    fn looks_for(&self, looked_for: LookedFor) {
        self.lookahead.borrow_mut().look_for(looked_for);
    }

    /// Starts the walk at the statement at `pos`, after statements that an earlier walk
    /// visited, see `WalkParams::from`. They are only looked at, like by
    /// [`Self::triggers_of`], which sees the statements before the current one.
    pub(crate) fn skip_to(&mut self, pos: usize) {
        debug_assert_eq!(self.pos, 0, "only before the first statement");
        self.pos = pos;
    }

    /// Leaves the statements of function bodies, by position, out of
    /// [`Self::later_function_stmts`] and of the statements that drop triggers or their tables,
    /// see [`Self::triggers_of`]: they run when the function is called, not with the file.
    ///
    /// Cost: a pass over the statements.
    pub fn without_body_stmts(mut self, in_body: impl Fn(usize) -> bool) -> Self {
        self.in_body = (0..self.stmts.len()).map(in_body).collect();
        let in_body = &self.in_body;
        self.function_stmts
            .retain(|&(_, position)| !in_body.get(position).is_some_and(|&in_body| in_body));
        self
    }

    /// Whether the statement at `position` is one of a function body, see
    /// [`Self::without_body_stmts`].
    fn in_body(&self, position: usize) -> bool {
        self.in_body.get(position).is_some_and(|&in_body| in_body)
    }

    /// Sets what the resolution of each statement collects.
    pub fn with_resolve_options(mut self, resolve_options: ResolveOptions) -> Self {
        self.resolve_options = resolve_options;
        self
    }

    /// Sets where the statements start in the file, where the last one ends, and whether it ends
    /// with a semicolon.
    pub fn with_positions(
        mut self,
        starts: Vec<TextSize>,
        end: TextSize,
        terminated: bool,
    ) -> Self {
        self.starts = starts;
        self.end = Some(end);
        self.terminated = terminated;
        self
    }

    /// Where to insert what, relative to the start of the current statement, to add the
    /// statement `sql` after the last statement of the file, or of the section: on a new line,
    /// after a semicolon if the last statement doesn't end with one.
    pub fn append_statement(&self, sql: &str) -> Option<(TextSize, String)> {
        self.looks_ahead();
        let offset = self.end?.checked_sub(*self.starts.get(self.pos)?)?;
        let separator = if self.terminated { "\n" } else { ";\n" };
        Some((offset, format!("{separator}{sql}")))
    }

    /// Sets the number of statements of the file, if it differs from the parsed statements, e.g.
    /// because some don't parse.
    pub fn with_stmt_count(mut self, stmt_count: usize) -> Self {
        self.stmt_count = stmt_count;
        self
    }

    /// The statements before the current one.
    pub fn previous_stmts(&self) -> &[&'a pgls_query::NodeEnum] {
        self.stmts.get(..self.pos).unwrap_or(self.stmts)
    }

    /// The statements after the current one.
    pub fn later_stmts(&self) -> &[&'a pgls_query::NodeEnum] {
        self.looks_ahead();
        self.stmts.get(self.pos + 1..).unwrap_or_default()
    }

    /// The statements that create, alter, rename, move or drop a function named `name`, in any
    /// schema, that the file runs after the current one, or after the one at `after`, a position
    /// that this iterator returned, in order with their positions.
    ///
    /// Cost: a binary search over the function statements of the file.
    pub fn later_function_stmts<'s>(
        &'s self,
        name: &'s str,
        after: Option<usize>,
    ) -> impl Iterator<Item = (usize, &'a NodeEnum)> + 's {
        self.looks_for(LookedFor::Function(name.to_owned()));
        let after = after.map_or(self.pos, |after| after.max(self.pos));
        let start = self
            .function_stmts
            .partition_point(|&(other, position)| (other, position) <= (name, after));
        self.function_stmts
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take_while(move |&&(other, _)| other == name)
            .filter_map(|&(_, position)| Some((position, *self.stmts.get(position)?)))
    }

    /// The `DROP SCHEMA ... CASCADE` statements that the file runs after the current one, or
    /// after the one at `after`, and before the one at `before`, positions that
    /// [`Self::later_function_stmts`] returned, in order. They drop the functions in the schemas
    /// too.
    ///
    /// Cost: a binary search over the schema drops of the file.
    pub fn schema_drops_between(
        &self,
        after: Option<usize>,
        before: usize,
    ) -> impl Iterator<Item = &'a DropStmt> + '_ {
        self.looks_for(LookedFor::SchemaDrops);
        let after = after.map_or(self.pos, |after| after.max(self.pos));
        let start = self
            .schema_drops
            .partition_point(|&position| position <= after);
        self.schema_drops
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take_while(move |&&position| position < before)
            .filter_map(|&position| match self.stmts.get(position)? {
                NodeEnum::DropStmt(drop) => Some(drop),
                _ => None,
            })
    }

    /// The number of statements that the file runs, including those that don't parse.
    /// Statements in function bodies don't count.
    pub fn stmt_count(&self) -> usize {
        self.looks_ahead();
        self.stmt_count
    }

    /// Whether the next statement runs in a transaction block. Without migration sections we
    /// don't know whether the migration tool runs the file in a transaction. Migration tools
    /// usually do, so a file with more than one statement is assumed to.
    pub fn in_transaction(&self) -> bool {
        self.session.in_transaction().unwrap_or_else(|| {
            self.lookahead.borrow_mut().statement_count = true;
            self.stmt_count > 1
        })
    }

    /// The catalog that the current statement sees: that of the file, or in a PL/pgSQL body,
    /// with the changes of the statements of the body before it.
    pub fn catalog(&self) -> &Catalog {
        self.body_catalog.as_ref().unwrap_or(&self.catalog)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The catalog of the file after the statements.
    pub fn into_catalog(self) -> Catalog {
        self.catalog
    }

    /// Records a statement that may have changed the catalog in ways it can't model, e.g. one
    /// that doesn't parse.
    pub fn taint_catalog(&mut self) {
        self.catalog.taint();
    }

    /// The next statements are part of a query with more than one statement, see
    /// [`Session::begin_implicit_block`].
    pub fn begin_implicit_block(&mut self) {
        self.session.begin_implicit_block();
    }

    /// The query started with [`Self::begin_implicit_block`] ended.
    pub fn end_implicit_block(&mut self) {
        self.session.end_implicit_block();
    }

    /// The name resolution of the current statement `stmt` against the catalog and the search
    /// path as it sees them. It is computed once, on the first call, and shared by everything
    /// that looks at the statement: lint rules, the editor features, and the catalog, which gets
    /// the columns of the relation a view or `CREATE TABLE AS` creates from its output.
    ///
    /// A PL/pgSQL function body runs when the function is called, after the statements of the
    /// file that come after the function, like the `CREATE TABLE` of a table it fills, or the
    /// function it calls. A finding of a statement of a function body is only kept if it is also
    /// one with the catalog after the rest of the file, see [`Self::later_catalog`]. The body of a
    /// `DO` block runs in place, see [`Self::in_do_block`].
    ///
    /// Cost: one resolution of the statement, see [`resolve`], and a second one for a statement
    /// of a PL/pgSQL function body with findings.
    pub fn resolution(&self, stmt: &AnalysableStatement) -> &Resolution {
        debug_assert!(
            self.stmts
                .get(self.pos)
                .is_some_and(|current| std::ptr::eq(*current, &*stmt.root)),
            "the resolution is that of the current statement"
        );
        self.resolution.get_or_init(|| {
            let function = stmt.function.as_ref();
            let sql = stmt.sql.as_deref();
            let references = self
                .resolve_options
                .collect_references
                .of(function.is_some());
            // `NEW` and `OLD` are rows of the table of the function's triggers.
            let with_trigger_row = self
                .body_trigger_row()
                .cloned()
                .zip(function)
                .map(|(row, function)| function.with_trigger_row(row));
            let function = with_trigger_row
                .as_ref()
                .or(function)
                .map(|function| (function, self.body_transition_tables()));
            let mut resolution =
                self.resolve_with(&stmt.root, self.catalog(), function, sql, references);
            if stmt.is_plpgsql() && !self.in_do_block() && !resolution.findings.is_empty() {
                // Only for the findings.
                let later =
                    self.resolve_with(&stmt.root, self.later_catalog(), function, sql, false);
                resolution
                    .findings
                    .retain(|finding| later.findings.contains(finding));
            }
            resolution
        })
    }

    fn resolve(&self, stmt: &NodeEnum) -> &Resolution {
        self.resolution.get_or_init(|| {
            let references = self.resolve_options.collect_references.of(false);
            self.resolve_with(stmt, self.catalog(), None, None, references)
        })
    }

    /// `function` is the function whose body `stmt` is in, with the transition tables of its
    /// triggers, see [`BodyFunction::transition_tables`].
    fn resolve_with(
        &self,
        stmt: &NodeEnum,
        catalog: &Catalog,
        function: Option<(&FunctionContext, Option<&[TransitionTable]>)>,
        sql: Option<&str>,
        collect_references: bool,
    ) -> Resolution {
        resolve(ResolveParams {
            stmt,
            catalog,
            search_path: self.session.search_path(),
            function: function.map(|(function, _)| function),
            transition_tables: function.and_then(|(_, names)| names),
            sql,
            collect_references,
            collect_lookups: self.resolve_options.collect_lookups,
        })
    }

    /// The transition tables of the triggers that run `function`, a PL/pgSQL trigger function for
    /// `INSERT`, `UPDATE` and `DELETE`, of its name: those of the `CREATE TRIGGER` statements of
    /// the file, before or after it, and of the triggers of the database ([`CreateTrigger`]),
    /// but not those that the file drops before it, see [`Self::triggers_of`]. `None` if no
    /// trigger that runs it is known, like when a later migration creates it, or after a
    /// statement the catalog can't model: a trigger may give any name to its transition tables.
    ///
    /// A transition table has the columns of the table of its triggers, as they see it, see
    /// [`Self::trigger_table`]. Its [`TransitionTable::columns`] are only set if every trigger
    /// that names it is on that table.
    ///
    /// Cost: [`Self::triggers_of`], a pass over the triggers of the database, and
    /// [`Self::trigger_table`] for each trigger with transition tables.
    ///
    /// [`CreateTrigger`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/trigger.c#L161
    pub fn transition_tables(&self, function: &str) -> Option<Vec<TransitionTable>> {
        if self.catalog().is_tainted() {
            return None;
        }
        let mut triggers = 0usize;
        // Each transition table with the table of its triggers.
        let mut tables: Vec<(String, Option<RelationInfo>)> = Vec::new();
        let mut add = |name: &str, table: &Option<RelationInfo>| {
            let key = |table: &Option<RelationInfo>| {
                table
                    .as_ref()
                    .map(|table| (table.schema.clone(), table.name.clone()))
            };
            match tables.iter_mut().find(|(known, _)| known == name) {
                Some((_, known)) if key(known) != key(table) => *known = None,
                Some(_) => {}
                None => tables.push((name.to_owned(), table.clone())),
            }
        };
        for (index, trigger) in self.triggers_of(function) {
            triggers += 1;
            if trigger.transition_rels.is_empty() {
                continue;
            }
            let table = trigger.relation.as_ref().and_then(|relation| {
                self.trigger_table(QualifiedName::of_range_var(relation), Some(index))
            });
            for relation in &trigger.transition_rels {
                if let Some(NodeEnum::TriggerTransition(transition)) = &relation.node {
                    add(&transition.name, &table);
                }
            }
        }
        for trigger in self.snapshot_triggers_of(function) {
            triggers += 1;
            if trigger.old_table.is_none() && trigger.new_table.is_none() {
                continue;
            }
            let table = self.trigger_table(Self::snapshot_trigger_table(trigger), None);
            for name in trigger.old_table.iter().chain(&trigger.new_table) {
                add(name, &table);
            }
        }
        if triggers == 0 {
            return None;
        }
        Some(
            tables
                .into_iter()
                .map(|(name, table)| TransitionTable {
                    name,
                    columns: table.and_then(|table| table.columns),
                })
                .collect(),
        )
    }

    /// The statements after the current one that create, alter, rename or drop a relation named
    /// `name`, in any schema, which may change the rows of the table that a trigger function
    /// gets when its trigger fires, in order, with their index in `stmts`.
    ///
    /// Cost: a pass over the statements once, to find those that may change a relation, then a
    /// pass over the later ones.
    fn later_relation_changes<'s>(
        &'s self,
        name: &'s str,
    ) -> impl Iterator<Item = (usize, &'a NodeEnum)> + 's {
        self.looks_for(LookedFor::Relation(name.to_owned()));
        let stmts = self.stmts;
        let changes = self.relation_changes.get_or_init(|| {
            stmts
                .iter()
                .enumerate()
                .filter(|(_, stmt)| {
                    matches!(
                        stmt,
                        NodeEnum::CreateStmt(_)
                            | NodeEnum::AlterTableStmt(_)
                            | NodeEnum::RenameStmt(_)
                            | NodeEnum::DropStmt(_)
                    )
                })
                .map(|(index, _)| index)
                .collect()
        });
        let later = changes.partition_point(|&index| index <= self.pos);
        changes
            .get(later..)
            .unwrap_or_default()
            .iter()
            .filter_map(|&index| Some((index, *stmts.get(index)?)))
            .filter(move |(_, stmt)| {
                let mut named = false;
                for_each_changed_relation(stmt, |changed| named |= changed == name);
                named
            })
    }

    /// The table `table` of a trigger, as the `CREATE TRIGGER` at the index `trigger` in `stmts`
    /// sees it, or a trigger of the database if `None`: as the current statement sees it if no
    /// later statement changes a table of its name, see [`Self::later_relation_changes`]. If it
    /// doesn't exist yet, and the only later change is the `CREATE TABLE` that creates it,
    /// before the trigger, it is the table this statement creates: a trigger runs on its table
    /// as it is when the trigger is created. `None` if a later statement changes it otherwise,
    /// or it isn't certain.
    ///
    /// Cost: a relation lookup and [`Self::later_relation_changes`], and for a table that the
    /// file creates later, [`Catalog::created_table`].
    fn trigger_table(
        &self,
        table: QualifiedName<'_>,
        trigger: Option<usize>,
    ) -> Option<RelationInfo> {
        let catalog = self.catalog();
        let search_path = self.session.search_path();
        let found = catalog.relation(table.schema, table.name, search_path);
        let mut changes = self.later_relation_changes(table.name);
        match (changes.next(), changes.next()) {
            (None, _) => found.found(),
            (Some((created, NodeEnum::CreateStmt(create))), None)
                if found.is_missing()
                    && !create.if_not_exists
                    && !self.in_body(created)
                    && trigger.is_some_and(|trigger| created < trigger) =>
            {
                // Where the trigger finds it: in its schema, or in one of the search path, where
                // no table of its name was.
                catalog
                    .created_table(create, search_path)
                    .filter(|created| match table.schema {
                        Some(schema) => schema == created.schema,
                        None => search_path.contains(&created.schema),
                    })
            }
            _ => None,
        }
    }

    /// The table that the triggers that run the trigger function `function` are on, if it is one
    /// for all of them and each fires for each row, so that `NEW` and `OLD` are rows of the
    /// table, like plpgsql_check checks a trigger function with the table of its trigger. The
    /// triggers are the `CREATE TRIGGER` statements of the file that run a function of this
    /// name, before or after the function, and those of the database, but not those that the
    /// file drops before it, see [`Self::triggers_of`]. The table is as the triggers see it, see
    /// [`Self::trigger_table`]. `None` if one fires for each statement or is on another table,
    /// or if a later statement of the file changes the table, which may change the row the
    /// function gets when the trigger fires.
    ///
    /// If no trigger runs the function, the table is `relid`, the names that plpgsql_check's
    /// in-comment option `relid` gives, see [`PlpgsqlNames::relid`], as the database's triggers
    /// see their tables. The triggers win over it, since they are what runs the function. `None`
    /// without it.
    ///
    /// [`PlpgsqlNames::relid`]: pgls_resolve::PlpgsqlNames::relid
    ///
    /// Cost: [`Self::triggers_of`], a pass over the triggers of the database, and
    /// [`Self::trigger_table`] per trigger, or for `relid`.
    pub fn trigger_relation(
        &self,
        function: &str,
        relid: Option<&[String]>,
    ) -> Option<RelationInfo> {
        // The tables, by name and the index of their trigger in `stmts`, and whether every
        // trigger fires for each row.
        let mut tables: Vec<(QualifiedName<'_>, Option<usize>)> = Vec::new();
        let mut every_row = true;
        for (index, trigger) in self.triggers_of(function) {
            let relation = trigger.relation.as_ref()?;
            every_row &= trigger.row;
            tables.push((QualifiedName::of_range_var(relation), Some(index)));
        }
        for trigger in self.snapshot_triggers_of(function) {
            every_row &= trigger.affected == TriggerAffected::Row;
            tables.push((Self::snapshot_trigger_table(trigger), None));
        }
        if !every_row {
            return None;
        }
        if tables.is_empty() {
            let (catalog, schema, name) = match relid? {
                [name] => (None, None, name),
                [schema, name] => (None, Some(schema.as_str()), name),
                [catalog, schema, name] => (Some(catalog.as_str()), Some(schema.as_str()), name),
                _ => return None,
            };
            let table = QualifiedName {
                catalog,
                schema,
                name,
            };
            return self.trigger_table(table, None);
        }
        let mut relations = tables
            .into_iter()
            .map(|(table, trigger)| self.trigger_table(table, trigger));
        let first = relations.next()??;
        let one_table = relations.all(|relation| {
            relation.is_some_and(|relation| {
                relation.schema == first.schema && relation.name == first.name
            })
        });
        one_table.then_some(first)
    }

    /// The row type of [`Self::trigger_relation`]: `NEW` and `OLD` of the trigger function
    /// `function`. For a table that the catalog of the current statement doesn't have yet, see
    /// [`Self::trigger_table`], a row type with the columns of the table as the triggers see
    /// it, and no type identity ([`RelationInfo::row_type`]).
    ///
    /// Cost: [`Self::trigger_relation`] and a type lookup.
    pub fn trigger_row(&self, function: &str, relid: Option<&[String]>) -> Option<Arc<TypeInfo>> {
        let relation = self.trigger_relation(function, relid)?;
        match self.catalog().type_(
            Some(&relation.schema),
            &relation.name,
            self.session.search_path(),
        ) {
            Lookup::Found(info) => (info.kind == Some(TypeKind::Composite)).then_some(info),
            Lookup::Missing => Some(Arc::new(relation.row_type())),
            Lookup::Unknown => None,
        }
    }

    /// The `CREATE TRIGGER` statements of the file, or of its section, that execute a function
    /// named `function`, in any schema, before and after the current statement: a trigger
    /// function runs from the triggers created after it too. In order, with their index in
    /// `stmts`. Leaves out those that a statement before the current one drops or replaces,
    /// which don't run a function created by the current statement, see [`Self::drops_trigger`].
    ///
    /// Cost: a pass over the statements and sorts once, then a binary search, and
    /// [`Self::drops_trigger`] for each trigger.
    pub fn triggers_of<'s>(
        &'s self,
        function: &'s str,
    ) -> impl Iterator<Item = (usize, &'a CreateTrigStmt)> + 's {
        // The triggers that the statements after the current one create.
        self.looks_for(LookedFor::TriggersOf(function.to_owned()));
        let stmts = self.stmts;
        // The trigger at an index of `stmts`, with the name of the function it executes.
        let trigger = move |index: usize| match stmts.get(index) {
            Some(stmt @ NodeEnum::CreateTrigStmt(trigger)) => {
                Some((&**trigger, trigger_function(stmt)?))
            }
            _ => None,
        };
        let created = &self.trigger_index().created;
        let first = created
            .partition_point(|&index| trigger(index).is_some_and(|(_, name)| name < function));
        created
            .get(first..)
            .unwrap_or_default()
            .iter()
            .map_while(move |&index| {
                let (trigger, _) = trigger(index).filter(|(_, name)| *name == function)?;
                Some((index, trigger))
            })
            .filter(move |&(index, trigger)| {
                !trigger.relation.as_ref().is_some_and(|relation| {
                    self.drops_trigger(
                        &trigger.trigname,
                        QualifiedName::of_range_var(relation),
                        Some(index),
                    )
                })
            })
    }

    /// The triggers of the database that execute a function named `function`, in any schema,
    /// see [`Catalog::snapshot_triggers_of`], but not those that a statement before the current
    /// one drops, see [`Self::drops_trigger`].
    ///
    /// Cost: a pass over the triggers of the database, and [`Self::drops_trigger`] for each
    /// trigger of the function.
    fn snapshot_triggers_of<'s>(
        &'s self,
        function: &'s str,
    ) -> impl Iterator<Item = &'s Trigger> + 's {
        self.catalog()
            .snapshot_triggers_of(function)
            .filter(|trigger| {
                !self.drops_trigger(&trigger.name, Self::snapshot_trigger_table(trigger), None)
            })
    }

    /// The name of the table of `trigger`, a trigger of the database.
    fn snapshot_trigger_table(trigger: &Trigger) -> QualifiedName<'_> {
        QualifiedName {
            catalog: None,
            schema: Some(&trigger.table_schema),
            name: &trigger.table_name,
        }
    }

    /// Whether a statement of the file before the current one, and after the trigger `name` on
    /// `table` was created by the statement at the index `created` in `stmts`, or in the
    /// database if `None`, drops it: a `DROP TRIGGER` ([`RemoveTriggerById`]), a
    /// `CREATE OR REPLACE TRIGGER` of the name on the table ([`CreateTriggerFiringOn`]), or the
    /// `DROP` of the table, which drops its triggers ([`RemoveRelations`]). Then the trigger
    /// doesn't run a function that the current statement creates. Not if the file renames a
    /// trigger of the name, or renames or moves a relation of the table's name: a later drop of
    /// the name may then drop another one. The tables are the same if they have the same schema
    /// and name, or are the same relation as the current statement sees them.
    ///
    /// Cost: binary searches over the changes of triggers and of relations, and a relation
    /// lookup for each drop of the name whose table has another schema.
    ///
    /// [`RemoveTriggerById`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/trigger.c#L1285
    /// [`CreateTriggerFiringOn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/trigger.c#L178
    /// [`RemoveRelations`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L1547
    fn drops_trigger(&self, name: &str, table: QualifiedName<'_>, created: Option<usize>) -> bool {
        // The renames after the current statement count too.
        self.looks_for(LookedFor::Trigger(name.to_owned()));
        self.looks_for(LookedFor::Relation(table.name.to_owned()));
        let index = self.trigger_index();
        let first = index.changed.partition_point(|&index| {
            self.changed_trigger(index)
                .is_some_and(|(other, _)| other < name)
        });
        let triggers = index
            .changed
            .get(first..)
            .unwrap_or_default()
            .iter()
            .map_while(|&index| {
                let (other, on) = self.changed_trigger(index)?;
                (other == name).then_some((index, on))
            });
        let first = index.tables.partition_point(|&(index, object)| {
            self.changed_table(index, object)
                .is_some_and(|(other, _)| other < table.name)
        });
        let tables = index
            .tables
            .get(first..)
            .unwrap_or_default()
            .iter()
            .map_while(|&(index, object)| {
                let (other, on) = self.changed_table(index, object)?;
                (other == table.name).then_some((index, on))
            });
        let schema = |name: QualifiedName<'_>| {
            let relation = self
                .catalog()
                .relation(name.schema, name.name, self.session.search_path())
                .found()?;
            Some(relation.schema)
        };
        let same_table = |other: QualifiedName<'_>| {
            other.name == table.name
                && (other.schema == table.schema
                    || schema(other).is_some_and(|other| schema(table) == Some(other)))
        };
        let mut dropped = false;
        for (index, on) in triggers.chain(tables) {
            // A rename of a trigger of the name, or of a relation of the table's name.
            let Some(on) = on else {
                return false;
            };
            dropped |=
                index < self.pos && created.is_none_or(|created| created < index) && same_table(on);
        }
        dropped
    }

    /// [`changed_trigger`] of the statement at `index` in `stmts`.
    fn changed_trigger(&self, index: usize) -> Option<(&'a str, Option<QualifiedName<'a>>)> {
        changed_trigger(*self.stmts.get(index)?)
    }

    /// [`changed_table`] of the statement at `index` in `stmts`.
    fn changed_table(
        &self,
        index: usize,
        object: usize,
    ) -> Option<(&'a str, Option<QualifiedName<'a>>)> {
        changed_table(*self.stmts.get(index)?, object)
    }

    /// The statements of the file that create, drop, replace or rename a trigger, and those that
    /// drop, rename or move a relation, see [`TriggerIndex`].
    ///
    /// Cost: a pass over the statements and sorts, once.
    fn trigger_index(&self) -> &TriggerIndex {
        self.triggers.get_or_init(|| {
            let mut created = Vec::new();
            let mut changed = Vec::new();
            let mut tables = Vec::new();
            for (index, &stmt) in self.stmts.iter().enumerate() {
                if let Some(function) = trigger_function(stmt) {
                    created.push((function, index));
                }
                // A drop in a function body runs when the function is called.
                if let Some((trigger, table)) = self.changed_trigger(index)
                    && !(table.is_some() && self.in_body(index))
                {
                    changed.push((trigger, index));
                }
                for object in 0..changed_tables(stmt) {
                    if let Some((name, table)) = self.changed_table(index, object)
                        && !(table.is_some() && self.in_body(index))
                    {
                        tables.push((name, index, object));
                    }
                }
            }
            created.sort_unstable();
            changed.sort_unstable();
            tables.sort_unstable();
            let indices =
                |names: Vec<(&str, usize)>| names.into_iter().map(|(_, index)| index).collect();
            TriggerIndex {
                created: indices(created),
                changed: indices(changed),
                tables: tables
                    .into_iter()
                    .map(|(_, index, object)| (index, object))
                    .collect(),
            }
        })
    }

    /// The catalog of the file with the objects that the statements after the current one
    /// create, which a function may see when it is called between them. Statements that drop
    /// objects or columns are left out, since the function may be called before them, like a
    /// test that drops its tables at the end. Statements of function bodies are applied too, and
    /// the search path is that of the current statement: it may know objects that never exist
    /// together, which only drops findings. Computed once per section, the first time it is
    /// needed; a later statement then sees objects that the statements between them created
    /// too, which its catalog has as well.
    ///
    /// Cost: a copy of the catalog's maps, and applying the rest of the section.
    fn later_catalog(&self) -> &Catalog {
        self.looks_ahead();
        self.later_catalog.get_or_init(|| {
            let mut catalog = self.catalog.clone();
            let drops = |stmt: &NodeEnum| {
                matches!(stmt, NodeEnum::DropStmt(_))
                    || stmt
                        .alter_table_commands()
                        .any(|cmd| cmd.subtype() == AlterTableType::AtDropColumn)
            };
            for stmt in self.later_stmts().iter().filter(|stmt| !drops(stmt)) {
                catalog.apply(stmt, self.session.search_path(), None);
            }
            catalog
        })
    }

    /// Applies `stmt`, the current statement, a statement of a PL/pgSQL body, to the catalog
    /// that the later statements of the body see, but not to that of the file: the body runs
    /// when the function is called. Plain queries, like PL/pgSQL's expressions, change nothing.
    ///
    /// The statements of a `DO` block run in its transaction, so they also change the session,
    /// like the locks that the statements after them hold, see [`Self::in_do_block`]. Its
    /// expressions don't.
    ///
    /// Cost: a copy of the catalog's maps for the first statement of a body that changes it.
    pub fn apply_body_statement(&mut self, stmt: &AnalysableStatement) {
        debug_assert!(stmt.is_plpgsql(), "only the statements of PL/pgSQL bodies");
        if !is_plain_query(&stmt.root) {
            let output = creates_relation_from_query(&stmt.root)
                .then(|| self.resolution(stmt).output.as_ref()?.columns())
                .flatten();
            let catalog = self
                .body_catalog
                .get_or_insert_with(|| self.catalog.clone());
            catalog.apply(&stmt.root, self.session.search_path(), output.as_deref());
        }
        if self.in_do_block() && stmt.kind != Some(EmbeddedKind::PlpgsqlExpression) {
            let catalog = self.body_catalog.as_ref().unwrap_or(&self.catalog);
            self.session.apply_in_do_block(&stmt.root, catalog);
        }
    }

    /// `stmt`, the current statement, is one of the PL/pgSQL body of `function`: the first one
    /// the walk visits sets up what the statements of the body share of the function.
    ///
    /// Cost: [`Self::transition_tables`] and, for a trigger function, [`Self::trigger_row`], at
    /// the first statement of the body.
    pub fn begin_body(&mut self, function: &FunctionContext) {
        if self.body.is_none() {
            let names = function
                .plpgsql
                .as_ref()
                .map(|scope| &scope.names)
                .filter(|names| names.dml_trigger);
            self.body = Some(BodyFunction {
                transition_tables: names
                    .and_then(|_| self.transition_tables(&function.function_name)),
                trigger_row: names.and_then(|names| {
                    self.trigger_row(&function.function_name, names.relid.as_deref())
                }),
            });
        }
    }

    /// The row of `NEW` and `OLD` of the trigger function whose PL/pgSQL body the current
    /// statement is in, if its triggers are on one table, see [`Self::trigger_row`].
    pub fn body_trigger_row(&self) -> Option<&Arc<TypeInfo>> {
        self.body.as_ref()?.trigger_row.as_ref()
    }

    /// The transition tables of the triggers that run the function whose PL/pgSQL body the
    /// current statement is in, if it is a trigger function for `INSERT`, `UPDATE` and `DELETE`
    /// and they are known, see [`Self::transition_tables`].
    fn body_transition_tables(&self) -> Option<&[TransitionTable]> {
        self.body.as_ref()?.transition_tables.as_deref()
    }

    /// Whether the current statement is one of the body of a `DO` block. Postgres compiles and
    /// runs the body when the `DO` runs ([`plpgsql_inline_handler`]), so its statements see the
    /// catalog from before the `DO`, and change the session in its transaction, see
    /// [`Self::apply_body_statement`]. The `DO` changes the catalog of the file, if it may
    /// change it, and ends its transaction after them, see [`Self::end_body`].
    ///
    /// [`plpgsql_inline_handler`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_handler.c#L316
    pub fn in_do_block(&self) -> bool {
        self.do_block.is_some()
    }

    /// The statements of a PL/pgSQL body ended: the next statement sees the catalog of the file,
    /// after the `DO` block whose body they were, if they were one.
    pub fn end_body(&mut self) {
        self.body_catalog = None;
        self.body = None;
        if let Some((stmt, updates_catalog)) = self.do_block.take() {
            if updates_catalog {
                self.catalog.apply(stmt, self.session.search_path(), None);
            }
            self.session.apply(stmt, &self.catalog);
        }
    }

    /// Moves to the next statement.
    ///
    /// A statement that `runs` updates the session, and the catalog too if `updates_catalog`.
    /// Statements in the bodies of SQL functions are only analysed, not executed. A statement on
    /// placeholder names, like psql's `:name`, still takes its locks and changes the transaction,
    /// but the catalog can't follow it. A `DO` block changes the session, and the catalog if
    /// `updates_catalog`, after the statements of its body, see [`Self::in_do_block`].
    ///
    /// A view, `CREATE TABLE AS` or `SELECT INTO` creates a relation with the output columns of
    /// its query, from the statement's [`Self::resolution`]. If nothing resolved the statement,
    /// it is resolved here. Statements in function bodies don't run, so this resolution has no
    /// function context.
    pub fn next(&mut self, runs: bool, updates_catalog: bool) {
        if runs && let Some(stmt) = self.stmts.get(self.pos) {
            if matches!(stmt, NodeEnum::DoStmt(_)) {
                self.do_block = Some((stmt, updates_catalog));
            } else {
                if updates_catalog {
                    let output = creates_relation_from_query(stmt)
                        .then(|| self.resolve(stmt).output.as_ref()?.columns())
                        .flatten();
                    self.catalog
                        .apply(stmt, self.session.search_path(), output.as_deref());
                }
                self.session.apply(stmt, &self.catalog);
            }
        }
        self.resolution = OnceCell::new();
        self.pos += 1;
    }
}

/// The statements of a file that create, drop or rename a trigger, see
/// [`AnalysedFileContext::triggers_of`].
struct TriggerIndex {
    /// The indices in `stmts` of the `CREATE TRIGGER` statements, sorted by the name of the
    /// function they execute.
    created: Vec<usize>,
    /// The indices in `stmts` of the `DROP TRIGGER` and `CREATE OR REPLACE TRIGGER` statements
    /// outside of function bodies, and of the `ALTER TRIGGER ... RENAME` statements, sorted by
    /// the name of the trigger, see [`AnalysedFileContext::changed_trigger`].
    changed: Vec<usize>,
    /// The indices in `stmts` of the statements that drop relations outside of function bodies,
    /// with the position of each relation among those they drop, and of the statements that
    /// rename relations or move them to another schema, with 0, sorted by the name of the
    /// relation, see [`AnalysedFileContext::changed_table`].
    tables: Vec<(usize, usize)>,
}

/// What the statements of a PL/pgSQL body share of their function, see
/// [`AnalysedFileContext::begin_body`].
struct BodyFunction {
    /// The transition tables of the triggers that run the function, see
    /// [`AnalysedFileContext::transition_tables`].
    transition_tables: Option<Vec<TransitionTable>>,
    /// The row of `NEW` and `OLD`, if the function is a trigger function whose triggers are on
    /// one table, see [`AnalysedFileContext::trigger_row`].
    trigger_row: Option<Arc<TypeInfo>>,
}

/// Whether `stmt` creates a relation whose columns are the output columns of its query.
fn creates_relation_from_query(stmt: &NodeEnum) -> bool {
    match stmt {
        NodeEnum::ViewStmt(_) | NodeEnum::CreateTableAsStmt(_) => true,
        NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pgls_catalog::{
        Catalog, Schema, Session, Snapshot, Table, Trigger, TriggerAffected, TriggerEvent,
        TriggerTiming,
    };

    use super::AnalysedFileContext;

    /// `f` of the file context at the statement of `stmts` at `function`, in a database with
    /// the table `public.t` and `triggers` on it, which execute `f`.
    fn at_function<T>(
        triggers: &[(&str, Option<&str>)],
        stmts: &[&str],
        function: usize,
        f: impl FnOnce(&AnalysedFileContext) -> T,
    ) -> T {
        let snapshot = Snapshot {
            schemas: vec![Schema {
                name: "public".to_owned(),
                ..Default::default()
            }],
            tables: vec![Table {
                id: 1,
                schema: "public".to_owned(),
                name: "t".to_owned(),
                ..Default::default()
            }],
            triggers: triggers
                .iter()
                .map(|&(name, new_table)| Trigger {
                    name: name.to_owned(),
                    table_name: "t".to_owned(),
                    table_schema: "public".to_owned(),
                    proc_name: "f".to_owned(),
                    proc_schema: "public".to_owned(),
                    affected: TriggerAffected::Statement,
                    timing: TriggerTiming::After,
                    events: vec![TriggerEvent::Insert],
                    old_table: None,
                    new_table: new_table.map(str::to_owned),
                })
                .collect(),
            ..Default::default()
        };
        let roots: Vec<_> = stmts
            .iter()
            .map(|sql| pgls_query::parse(sql).unwrap().into_root().unwrap())
            .collect();
        let stmts: Vec<_> = roots.iter().collect();
        let mut file_context = AnalysedFileContext::new(
            &stmts,
            Catalog::from_snapshot(Arc::new(snapshot)),
            Session::new(vec!["public".to_owned()]),
        );
        for _ in 0..function {
            file_context.next(true, true);
        }
        f(&file_context)
    }

    /// The names of the transition tables of the trigger function `f`, created by the statement
    /// of `stmts` at `function`, see [`at_function`].
    fn transition_table_names(
        triggers: &[(&str, Option<&str>)],
        stmts: &[&str],
        function: usize,
    ) -> Option<Vec<String>> {
        at_function(triggers, stmts, function, |file_context| {
            let tables = file_context.transition_tables("f")?;
            Some(tables.into_iter().map(|table| table.name).collect())
        })
    }

    #[test]
    fn database_triggers_that_the_file_drops_before_the_function_dont_run_it() {
        let triggers = [("with_rows", Some("new_rows")), ("without_rows", None)];
        let function =
            "create function f() returns trigger language plpgsql as $$ begin return null; end $$";
        assert_eq!(
            transition_table_names(&triggers, &[function], 0),
            Some(vec!["new_rows".to_owned()])
        );
        assert_eq!(
            transition_table_names(&triggers, &["drop trigger with_rows on t", function], 1),
            Some(vec![])
        );
        // Dropped after the function: the trigger may run it before.
        assert_eq!(
            transition_table_names(&triggers, &[function, "drop trigger with_rows on t"], 0),
            Some(vec!["new_rows".to_owned()])
        );
        // A drop of a trigger on another table.
        assert_eq!(
            transition_table_names(&triggers, &["drop trigger with_rows on u", function], 1),
            Some(vec!["new_rows".to_owned()])
        );
        // Renamed: the drop may drop nothing.
        assert_eq!(
            transition_table_names(
                &triggers,
                &[
                    "alter trigger with_rows on t rename to renamed",
                    "drop trigger if exists with_rows on t",
                    function
                ],
                2
            ),
            Some(vec!["new_rows".to_owned()])
        );
        // Without triggers, any name may be a transition table.
        assert_eq!(
            transition_table_names(
                &triggers,
                &[
                    "drop trigger with_rows on public.t",
                    "drop trigger without_rows on t",
                    function
                ],
                2
            ),
            None
        );
    }

    #[test]
    fn database_triggers_whose_table_the_file_drops_or_that_it_replaces_dont_run_it() {
        let triggers = [("with_rows", Some("new_rows")), ("without_rows", None)];
        let function =
            "create function f() returns trigger language plpgsql as $$ begin return null; end $$";
        // Dropping the table drops its triggers.
        assert_eq!(
            transition_table_names(
                &triggers,
                &["drop table if exists u, public.t", function],
                1
            ),
            None
        );
        assert_eq!(
            transition_table_names(
                &triggers,
                &["drop table t", "create table t (a int)", function],
                2
            ),
            None
        );
        // `t` doesn't exist any more, so the tables can't be matched.
        assert_eq!(
            transition_table_names(&triggers, &["drop table t", function], 1),
            Some(vec!["new_rows".to_owned()])
        );
        // Dropped after the function: the trigger may run it before.
        assert_eq!(
            transition_table_names(&triggers, &[function, "drop table public.t"], 0),
            Some(vec!["new_rows".to_owned()])
        );
        // Renamed: the triggers stay on `u`, and the drop drops another `t`.
        assert_eq!(
            transition_table_names(
                &triggers,
                &[
                    "alter table t rename to u",
                    "create table t (a int)",
                    "drop table t",
                    function
                ],
                3
            ),
            Some(vec!["new_rows".to_owned()])
        );
        // Replaced by a trigger of the name on the table.
        assert_eq!(
            transition_table_names(
                &triggers,
                &[
                    "create or replace trigger with_rows after insert on t \
                     for each statement execute function g()",
                    function
                ],
                1
            ),
            Some(vec![])
        );
        // Replaced by a trigger that executes the function too.
        assert_eq!(
            transition_table_names(
                &triggers,
                &[
                    "create or replace trigger with_rows after insert on t \
                     referencing new table as added for each statement execute function f()",
                    function
                ],
                1
            ),
            Some(vec!["added".to_owned()])
        );
    }

    #[test]
    fn trigger_rows_of_tables_created_after_the_function_have_their_columns() {
        let function =
            "create function f() returns trigger language plpgsql as $$ begin return new; end $$";
        let row = |stmts: &[&str]| {
            at_function(&[], stmts, 0, |file_context| {
                let row = file_context.trigger_row("f", None)?;
                let columns = row.attributes.clone()?;
                Some((
                    row.id.is_some(),
                    columns
                        .into_iter()
                        .map(|column| column.name)
                        .collect::<Vec<_>>(),
                ))
            })
        };
        assert_eq!(
            row(&[
                function,
                "create table orders (id int, total numeric)",
                "create trigger touched before update on orders \
                 for each row execute function f()",
            ]),
            Some((false, vec!["id".to_owned(), "total".to_owned()]))
        );
        // Triggers on two tables.
        assert_eq!(
            row(&[
                function,
                "create table orders (id int, total numeric)",
                "create table invoices (id int)",
                "create trigger touched before update on orders \
                 for each row execute function f()",
                "create trigger touched before update on invoices \
                 for each row execute function f()",
            ]),
            None
        );
    }
}
