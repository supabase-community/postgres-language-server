//! What a statement sees of the file: the catalog and the session after the statements before it.

use std::cell::OnceCell;

use pgls_catalog::typing::TypeId;
use pgls_catalog::{Catalog, RelationInfo, Session, TriggerAffected, TypeKind};
use pgls_query::{
    NodeEnum, QualifiedName,
    protobuf::{AlterTableType, CreateTrigStmt, DropStmt, RangeVar},
};
use pgls_query_ext::function_body::EmbeddedKind;
use pgls_resolve::{FunctionContext, Resolution, ResolveParams, TransitionTable, resolve};
use pgls_text_size::TextSize;

use crate::{AnalysableStatement, is_plain_query};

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

/// State of the file being analysed, as seen by the current statement.
///
/// In a file with migration sections, the file context is that of the current section.
pub struct AnalysedFileContext<'a> {
    pub stmts: &'a [&'a pgls_query::NodeEnum],
    pos: usize,
    /// The `CREATE FUNCTION` statements that the file runs, and those that alter, rename, move or
    /// drop a function ([`NodeEnum::function_objects`]), as the name of the function without its
    /// schema and the position of the statement, sorted, see [`Self::later_function_stmts`].
    function_stmts: Vec<(&'a str, usize)>,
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
    /// The `DO` block that ran last, until the next statement that runs: the statements of its
    /// body come after it, and see the catalog from before it, see [`Self::in_do_block`].
    do_block: Option<&'a NodeEnum>,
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
    /// The indices in `stmts` of the `CREATE TRIGGER` statements, sorted by the name of the
    /// function they execute, once needed, see [`Self::triggers_of`].
    triggers: OnceCell<Vec<usize>>,
    /// The indices in `stmts` of the statements that may change a relation, once needed, see
    /// [`Self::changes_relation_later`].
    relation_changes: OnceCell<Vec<usize>>,
}

impl<'a> AnalysedFileContext<'a> {
    /// Cost: a pass over the statements, and sorting the statements of functions by name.
    pub fn new(stmts: &'a [&'a pgls_query::NodeEnum], catalog: Catalog, session: Session) -> Self {
        let mut function_stmts: Vec<(&'a str, usize)> = stmts
            .iter()
            .enumerate()
            .flat_map(|(position, stmt)| {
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
                    .filter_map(move |name| Some((QualifiedName::of(name)?.name, position)))
            })
            .collect();
        function_stmts.sort_unstable();
        // A `DROP FUNCTION` may name the function twice, as overloads.
        function_stmts.dedup();
        let schema_drops = stmts
            .iter()
            .enumerate()
            .filter(|(_, stmt)| {
                matches!(stmt, NodeEnum::DropStmt(drop) if drop.cascaded_schemas().next().is_some())
            })
            .map(|(position, _)| position)
            .collect();
        Self {
            stmts,
            pos: 0,
            function_stmts,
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
        }
    }

    /// Leaves the statements of function bodies, by position, out of
    /// [`Self::later_function_stmts`]: they run when the function is called, not with the file.
    pub fn without_body_stmts(mut self, in_body: impl Fn(usize) -> bool) -> Self {
        self.function_stmts
            .retain(|&(_, position)| !in_body(position));
        self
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
        self.stmt_count
    }

    /// Whether the next statement runs in a transaction block. Without migration sections we
    /// don't know whether the migration tool runs the file in a transaction. Migration tools
    /// usually do, so a file with more than one statement is assumed to.
    pub fn in_transaction(&self) -> bool {
        self.session
            .in_transaction()
            .unwrap_or_else(|| self.stmt_count() > 1)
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
                .body
                .as_ref()
                .and_then(|body| body.trigger_row.clone())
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
    /// the file, before or after it, and of the triggers of the database ([`CreateTrigger`]).
    /// `None` if no trigger that runs it is known, like when a later migration creates it, or
    /// after a statement the catalog can't model: a trigger may give any name to its transition
    /// tables.
    ///
    /// A transition table has the columns of the table of its trigger. Its
    /// [`TransitionTable::table`] is only set if every trigger that names it is on that table, as
    /// the function sees it, and no later statement of the file changes a table of its name, like
    /// [`Self::changes_relation_later`].
    ///
    /// Cost: [`Self::triggers_of`], a pass over the triggers of the database, a lookup of the
    /// table of each trigger with transition tables, and [`Self::changes_relation_later`] once
    /// per table.
    ///
    /// [`CreateTrigger`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/trigger.c#L161
    pub fn transition_tables(&self, function: &str) -> Option<Vec<TransitionTable>> {
        let catalog = self.catalog();
        if catalog.is_tainted() {
            return None;
        }
        let search_path = self.session.search_path();
        let mut triggers = 0usize;
        let mut tables: Vec<TransitionTable> = Vec::new();
        let mut add = |name: &str, table: &Option<(String, String)>| match tables
            .iter_mut()
            .find(|known| known.name == name)
        {
            Some(known) if known.table != *table => known.table = None,
            Some(_) => {}
            None => tables.push(TransitionTable {
                name: name.to_owned(),
                table: table.clone(),
            }),
        };
        // The table of a trigger, by schema and name, as the function sees it.
        let table_of = |schema: Option<&str>, name: &str| {
            let relation = catalog.relation(schema, name, search_path).found()?;
            Some((relation.schema, relation.name))
        };
        for trigger in self.triggers_of(function) {
            triggers += 1;
            if trigger.transition_rels.is_empty() {
                continue;
            }
            let table = trigger.relation.as_ref().and_then(|relation| {
                let name = QualifiedName::of_range_var(relation);
                table_of(name.schema, name.name)
            });
            for relation in &trigger.transition_rels {
                if let Some(NodeEnum::TriggerTransition(transition)) = &relation.node {
                    add(&transition.name, &table);
                }
            }
        }
        for trigger in catalog.snapshot_triggers_of(function) {
            triggers += 1;
            if trigger.old_table.is_none() && trigger.new_table.is_none() {
                continue;
            }
            let table = table_of(Some(&trigger.table_schema), &trigger.table_name);
            for name in trigger.old_table.iter().chain(&trigger.new_table) {
                add(name, &table);
            }
        }
        if triggers == 0 {
            return None;
        }
        for transition in &mut tables {
            if transition
                .table
                .as_ref()
                .is_some_and(|(_, name)| self.changes_relation_later(name))
            {
                transition.table = None;
            }
        }
        Some(tables)
    }

    /// Whether a statement after the current one creates, alters, renames or drops a relation
    /// named `name`, in any schema, which may change the rows of the table that a trigger
    /// function gets when its trigger fires.
    ///
    /// Cost: a pass over the statements once, to find those that may change a relation, then a
    /// pass over the later ones.
    pub fn changes_relation_later(&self, name: &str) -> bool {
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
        let named =
            |relation: Option<&RangeVar>| relation.is_some_and(|relation| relation.relname == name);
        changes
            .get(later..)
            .unwrap_or_default()
            .iter()
            .filter_map(|&index| stmts.get(index))
            .any(|stmt| match stmt {
                NodeEnum::CreateStmt(create) => named(create.relation.as_ref()),
                NodeEnum::AlterTableStmt(alter) => named(alter.relation.as_ref()),
                NodeEnum::RenameStmt(rename) => named(rename.relation.as_ref()),
                NodeEnum::DropStmt(_) => stmt.iter().any(
                    |node| matches!(node, pgls_query::NodeRef::String(string) if string.sval == name),
                ),
                _ => false,
            })
    }

    /// The table that the triggers that run the trigger function `function` are on, if it is one
    /// for all of them and each fires for each row, so that `NEW` and `OLD` are rows of the
    /// table, like plpgsql_check checks a trigger function with the table of its trigger. The
    /// triggers are the `CREATE TRIGGER` statements of the file that run a function of this
    /// name, before or after the function, see [`Self::triggers_of`], and those of the database.
    /// The table is as the current statement sees it. `None` if no trigger runs the function, if
    /// one fires for each statement or is on another table, or if a later statement of the file
    /// creates, alters or drops a table of the name, which may change the row the function gets
    /// when the trigger fires.
    ///
    /// Cost: [`Self::triggers_of`], a pass over the triggers of the database, a relation lookup
    /// per trigger, and [`Self::changes_relation_later`].
    pub fn trigger_relation(&self, function: &str) -> Option<RelationInfo> {
        let search_path = self.session.search_path();
        let catalog = self.catalog();
        // The tables, by schema and name, and whether every trigger fires for each row.
        let mut tables: Vec<(Option<String>, String)> = Vec::new();
        let mut every_row = true;
        for trigger in self.triggers_of(function) {
            let relation = trigger.relation.as_ref()?;
            let name = QualifiedName::of_range_var(relation);
            every_row &= trigger.row;
            tables.push((name.schema.map(str::to_owned), name.name.to_owned()));
        }
        for trigger in catalog.snapshot_triggers_of(function) {
            every_row &= trigger.affected == TriggerAffected::Row;
            tables.push((
                Some(trigger.table_schema.clone()),
                trigger.table_name.clone(),
            ));
        }
        if !every_row {
            return None;
        }
        let mut relations = tables.iter().map(|(schema, name)| {
            catalog
                .relation(schema.as_deref(), name, search_path)
                .found()
        });
        let first = relations.next()??;
        let one_table = relations.all(|relation| {
            relation.is_some_and(|relation| {
                relation.schema == first.schema && relation.name == first.name
            })
        });
        (one_table && !self.changes_relation_later(&first.name)).then_some(first)
    }

    /// The row type of [`Self::trigger_relation`]: the type of `NEW` and `OLD` of the trigger
    /// function `function`.
    ///
    /// Cost: [`Self::trigger_relation`] and a type lookup.
    pub fn trigger_row(&self, function: &str) -> Option<TypeId> {
        let relation = self.trigger_relation(function)?;
        let info = self
            .catalog()
            .type_(
                Some(&relation.schema),
                &relation.name,
                self.session.search_path(),
            )
            .found()?;
        (info.kind == Some(TypeKind::Composite))
            .then_some(info.id)
            .flatten()
    }

    /// The `CREATE TRIGGER` statements of the file, or of its section, that execute a function
    /// named `function`, in any schema, before and after the current statement: a trigger
    /// function runs from the triggers created after it too.
    ///
    /// Cost: a pass over the statements and a sort of the triggers once, then a binary search.
    pub fn triggers_of<'s>(
        &'s self,
        function: &'s str,
    ) -> impl Iterator<Item = &'a CreateTrigStmt> + 's {
        let stmts = self.stmts;
        // The trigger at an index of `stmts`, with the name of the function it executes.
        let trigger = move |index: usize| match stmts.get(index) {
            Some(NodeEnum::CreateTrigStmt(trigger)) => {
                Some((&**trigger, QualifiedName::of(&trigger.funcname)?.name))
            }
            _ => None,
        };
        let triggers = self.triggers.get_or_init(|| {
            let mut triggers: Vec<_> = (0..stmts.len())
                .filter_map(|index| Some((trigger(index)?.1, index)))
                .collect();
            triggers.sort_unstable();
            triggers.into_iter().map(|(_, index)| index).collect()
        });
        let first = triggers
            .partition_point(|&index| trigger(index).is_some_and(|(_, name)| name < function));
        triggers
            .get(first..)
            .unwrap_or_default()
            .iter()
            .map_while(move |&index| trigger(index).filter(|(_, name)| *name == function))
            .map(|(trigger, _)| trigger)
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
            let dml_trigger = function
                .plpgsql
                .as_ref()
                .is_some_and(|scope| scope.names.dml_trigger);
            self.body = Some(BodyFunction {
                transition_tables: dml_trigger
                    .then(|| self.transition_tables(&function.function_name))
                    .flatten(),
                trigger_row: dml_trigger
                    .then(|| self.trigger_row(&function.function_name))
                    .flatten(),
            });
        }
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
    /// [`Self::apply_body_statement`]. The `DO` changes the catalog of the file and ends its
    /// transaction after them, see [`Self::end_body`].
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
        if let Some(stmt) = self.do_block.take() {
            self.catalog.apply(stmt, self.session.search_path(), None);
            self.session.apply(stmt, &self.catalog);
        }
    }

    /// Moves to the next statement.
    ///
    /// A statement that `runs` updates the session, and the catalog too if `updates_catalog`.
    /// Statements in the bodies of SQL functions are only analysed, not executed. A statement on
    /// placeholder names, like psql's `:name`, still takes its locks and changes the transaction,
    /// but the catalog can't follow it. A `DO` block changes the catalog and the session after
    /// the statements of its body, see [`Self::in_do_block`].
    ///
    /// A view, `CREATE TABLE AS` or `SELECT INTO` creates a relation with the output columns of
    /// its query, from the statement's [`Self::resolution`]. If nothing resolved the statement,
    /// it is resolved here. Statements in function bodies don't run, so this resolution has no
    /// function context.
    pub fn next(&mut self, runs: bool, updates_catalog: bool) {
        if runs && let Some(stmt) = self.stmts.get(self.pos) {
            if matches!(stmt, NodeEnum::DoStmt(_)) {
                self.do_block = Some(stmt);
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

/// What the statements of a PL/pgSQL body share of their function, see
/// [`AnalysedFileContext::begin_body`].
struct BodyFunction {
    /// The transition tables of the triggers that run the function, see
    /// [`AnalysedFileContext::transition_tables`].
    transition_tables: Option<Vec<TransitionTable>>,
    /// The type of `NEW` and `OLD`, if the function is a trigger function whose triggers are on
    /// one table, see [`AnalysedFileContext::trigger_row`].
    trigger_row: Option<TypeId>,
}

/// Whether `stmt` creates a relation whose columns are the output columns of its query.
fn creates_relation_from_query(stmt: &NodeEnum) -> bool {
    match stmt {
        NodeEnum::ViewStmt(_) | NodeEnum::CreateTableAsStmt(_) => true,
        NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_some(),
        _ => false,
    }
}
