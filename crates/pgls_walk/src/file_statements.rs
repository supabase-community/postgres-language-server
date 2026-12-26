//! The statements of a file as a statement of it sees them, and what it looked at of those after
//! it.
//!
//! What a statement has from the statements after it changes with an edit after it, so an edit
//! only keeps it if it was recorded what that is. [`FileStatements`] is the only thing that a walk
//! gives a statement to read the file with, its fields are private to this module, and each of its
//! methods that tells anything about the statements after the current one records it. A new reader
//! can't forget to.

use std::cell::{OnceCell, RefCell};

use pgls_query::{NodeEnum, QualifiedName, protobuf::ObjectType};
use pgls_text_size::TextSize;

#[cfg(doc)]
use crate::{AnalysedFileContext, Walk};

/// How many names [`Lookahead::looked_for`] keeps for a statement. A trigger function looks for a
/// few per trigger that runs it, so this is far more than it needs, unless hundreds of triggers
/// run it. A statement that looks for more counts as one that looks at all statements after it.
const LOOKED_FOR_MAX: usize = 256;

/// What a statement looked at of the statements after it, see [`Walk::looked_ahead`]. Lint keeps the diagnostics of the statements before
/// an edit only if the edit doesn't change it, see `pgls_analyser::AnalysisResult::lookahead`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lookahead {
    /// The statements after it, or anything that depends on them, like the end of the file or
    /// the number of its statements.
    pub later_statements: bool,
    /// Only whether the file has more than one statement, see
    /// [`AnalysedFileContext::in_transaction`].
    pub statement_count: bool,
    /// Only the statements after it that [`LookedFor::each_of`] has one of these for, and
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
/// what it looked for, see [`Self::each_of`], doesn't change what it found. Names are without
/// their schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LookedFor<N = String> {
    /// The statements that create, alter, rename, move or drop a function of the name, see
    /// [`AnalysedFileContext::later_function_stmts`].
    Function(N),
    /// The `DROP SCHEMA ... CASCADE` statements, see
    /// [`AnalysedFileContext::schema_drops_between`].
    SchemaDrops,
    /// The `CREATE TRIGGER` statements that execute a function of the name, see
    /// [`AnalysedFileContext::triggers_of`].
    TriggersOf(N),
    /// The statements that drop, replace or rename a trigger of the name, see [`changed_trigger`].
    Trigger(N),
    /// The statements that create, alter, rename, move or drop a relation of the name, see
    /// [`for_each_changed_relation`] and [`changed_tables`].
    Relation(N),
}

impl<'a> LookedFor<&'a str> {
    /// Calls `f` with what a statement before `stmt` finds `stmt` with. [`FileStatements::find`]
    /// finds the statements with it, so what a lookup finds and what an edit changes for it can't
    /// differ. May call `f` with the same one more than once.
    ///
    /// Cost: O(objects that the statement names).
    pub fn each_of(stmt: &'a NodeEnum, mut f: impl FnMut(Self)) {
        for name in function_names(stmt) {
            f(Self::Function(name));
        }
        if drops_schemas(stmt) {
            f(Self::SchemaDrops);
        }
        if let Some(function) = trigger_function(stmt) {
            f(Self::TriggersOf(function));
        }
        if let Some((trigger, _)) = changed_trigger(stmt) {
            f(Self::Trigger(trigger));
        }
        for (table, _) in changed_tables(stmt) {
            f(Self::Relation(table));
        }
        for_each_changed_relation(stmt, |name| f(Self::Relation(name)));
    }

    fn to_owned(self) -> LookedFor {
        match self {
            Self::Function(name) => LookedFor::Function(name.to_owned()),
            Self::SchemaDrops => LookedFor::SchemaDrops,
            Self::TriggersOf(name) => LookedFor::TriggersOf(name.to_owned()),
            Self::Trigger(name) => LookedFor::Trigger(name.to_owned()),
            Self::Relation(name) => LookedFor::Relation(name.to_owned()),
        }
    }
}

impl LookedFor {
    pub fn as_ref(&self) -> LookedFor<&str> {
        match self {
            Self::Function(name) => LookedFor::Function(name),
            Self::SchemaDrops => LookedFor::SchemaDrops,
            Self::TriggersOf(name) => LookedFor::TriggersOf(name),
            Self::Trigger(name) => LookedFor::Trigger(name),
            Self::Relation(name) => LookedFor::Relation(name),
        }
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
pub(crate) fn changed_trigger(stmt: &NodeEnum) -> Option<(&str, Option<QualifiedName<'_>>)> {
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

/// The relations that `stmt` drops, by name and with their name, or the one that it renames or moves
/// to another schema, by its old name and without a name.
pub(crate) fn changed_tables(
    stmt: &NodeEnum,
) -> impl Iterator<Item = (&str, Option<QualifiedName<'_>>)> {
    let drop = match stmt {
        NodeEnum::DropStmt(drop) => Some(drop),
        _ => None,
    };
    let renamed = match stmt {
        NodeEnum::RenameStmt(rename) if rename.rename_type().is_relation() => {
            rename.relation.as_ref()
        }
        NodeEnum::AlterObjectSchemaStmt(alter) if alter.object_type().is_relation() => {
            alter.relation.as_ref()
        }
        _ => None,
    };
    drop.into_iter()
        .flat_map(|drop| drop.relations())
        .map(|table| (table.name, Some(table)))
        .chain(renamed.map(|relation| (relation.relname.as_str(), None)))
}

/// Calls `f` with the name, without its schema, of each relation that `stmt` creates, alters,
/// renames or drops, see `AnalysedFileContext::later_relation_changes`. For a drop, with every
/// name in it, also those of schemas and other objects.
pub(crate) fn for_each_changed_relation<'a>(stmt: &'a NodeEnum, mut f: impl FnMut(&'a str)) {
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

/// The statements of a file, or of its section, and which one is the current one. See the module
/// documentation.
pub(crate) struct FileStatements<'a> {
    stmts: &'a [&'a NodeEnum],
    /// The position of the current statement in `stmts`.
    pos: usize,
    /// Whether each statement, by position, is one of a function body. Empty if none is.
    in_body: Vec<bool>,
    /// What each statement is found with, sorted, with its position, once needed. The names are
    /// copied: borrowed ones in a cell would tie `'a` to exactly the lifetime of the statements.
    index: OnceCell<Vec<(LookedFor, usize)>>,
    /// The number of statements that the file runs, including those that don't parse.
    count: usize,
    /// Where each statement starts, and where the last statement ends, including the ones that
    /// don't parse.
    starts: Vec<TextSize>,
    end: Option<TextSize>,
    /// Whether the last statement ends with a semicolon.
    terminated: bool,
    /// What the current statement looked at of those after it, see [`Self::take_lookahead`].
    lookahead: RefCell<Lookahead>,
}

impl<'a> FileStatements<'a> {
    pub(crate) fn new(stmts: &'a [&'a NodeEnum]) -> Self {
        Self {
            stmts,
            pos: 0,
            in_body: Vec::new(),
            index: OnceCell::new(),
            count: stmts.len(),
            starts: Vec::new(),
            end: None,
            terminated: true,
            lookahead: RefCell::default(),
        }
    }

    pub(crate) fn set_body_stmts(&mut self, in_body: impl Fn(usize) -> bool) {
        self.in_body = (0..self.stmts.len()).map(in_body).collect();
    }

    pub(crate) fn set_positions(&mut self, starts: Vec<TextSize>, end: TextSize, terminated: bool) {
        self.starts = starts;
        self.end = Some(end);
        self.terminated = terminated;
    }

    pub(crate) fn set_count(&mut self, count: usize) {
        self.count = count;
    }

    /// Makes the statement at `pos` the current one, before the first one was visited.
    pub(crate) fn skip_to(&mut self, pos: usize) {
        debug_assert_eq!(self.pos, 0, "only before the first statement");
        self.pos = pos;
    }

    /// Makes the next statement the current one.
    pub(crate) fn advance(&mut self) {
        self.pos += 1;
    }

    /// What the current statement looked at of those after it since the last call.
    pub(crate) fn take_lookahead(&self) -> Lookahead {
        self.lookahead.take()
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn current(&self) -> Option<&'a NodeEnum> {
        self.stmts.get(self.pos).copied()
    }

    /// The statements before the current one.
    pub(crate) fn previous(&self) -> &'a [&'a NodeEnum] {
        self.stmts.get(..self.pos).unwrap_or(self.stmts)
    }

    /// The statements after the current one. Records that it looked at all of them.
    pub(crate) fn later(&self) -> &'a [&'a NodeEnum] {
        self.lookahead.borrow_mut().later_statements = true;
        self.stmts.get(self.pos + 1..).unwrap_or_default()
    }

    /// The statements of the whole file, before and after the current one, that are found with
    /// `looked_for`, in order, see [`LookedFor::each_of`]. Records that the current statement
    /// looked for them.
    ///
    /// Cost: a pass over the statements and a sort of what they are found with, once, then a
    /// binary search.
    pub(crate) fn find<'s>(
        &'s self,
        looked_for: LookedFor<&'s str>,
    ) -> impl Iterator<Item = FoundStatement<'a>> + 's {
        self.lookahead.borrow_mut().look_for(looked_for.to_owned());
        let index = self.index.get_or_init(|| {
            let mut index = Vec::new();
            for (position, stmt) in self.stmts.iter().enumerate() {
                LookedFor::each_of(stmt, |found| index.push((found.to_owned(), position)));
            }
            index.sort_unstable();
            // A `DROP FUNCTION` may name the function twice, as overloads.
            index.dedup();
            index
        });
        let start = index.partition_point(|(other, _)| other.as_ref() < looked_for);
        index
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take_while(move |(other, _)| other.as_ref() == looked_for)
            .filter_map(|&(_, position)| {
                Some(FoundStatement {
                    position,
                    stmt: self.stmts.get(position)?,
                    in_body: self.in_body.get(position).is_some_and(|&in_body| in_body),
                })
            })
    }

    /// The number of statements that the file runs, including those that don't parse. Records that
    /// the current statement looked at all of them.
    pub(crate) fn count(&self) -> usize {
        self.lookahead.borrow_mut().later_statements = true;
        self.count
    }

    /// Whether the file runs more than one statement. Records only that.
    pub(crate) fn are_several(&self) -> bool {
        self.lookahead.borrow_mut().statement_count = true;
        self.count > 1
    }

    /// Where the last statement ends, relative to the start of the current one, and whether it
    /// ends with a semicolon. Records that the current statement looked at all of them.
    pub(crate) fn end(&self) -> Option<(TextSize, bool)> {
        self.lookahead.borrow_mut().later_statements = true;
        let end = self.end?.checked_sub(*self.starts.get(self.pos)?)?;
        Some((end, self.terminated))
    }
}

/// A statement that [`FileStatements::find`] found.
#[derive(Clone, Copy)]
pub(crate) struct FoundStatement<'a> {
    pub(crate) position: usize,
    pub(crate) stmt: &'a NodeEnum,
    /// Whether it is one of a function body, which runs when the function is called.
    pub(crate) in_body: bool,
}
