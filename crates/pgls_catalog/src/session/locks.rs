//! Lock and constraint state of the current transaction, for the safety rules.
//!
//! The state is reset at the end of each transaction, to avoid false positives across separate
//! transactions in the same file.

use pgls_query::{
    NodeEnum, QualifiedName,
    protobuf::{self, DropBehavior, ObjectType},
};

use super::{
    lock_level::{LockMode, TableLock, alter_table_lock, relation_locks},
    names::{ConstraintNames, QualifiedNames},
};
use crate::Catalog;

#[derive(Debug, Default, Clone)]
pub(super) struct Locks {
    /// Objects (schema, name) created in this transaction, in the schema Postgres created them in
    created_objects: QualifiedNames,
    /// Those of `created_objects` with a foreign key to a table that this transaction didn't
    /// create, which `DROP TABLE` locks too
    references_existing: QualifiedNames,
    /// Whether an ACCESS EXCLUSIVE lock is currently being held, set by an `ALTER TABLE` that
    /// takes one on an existing table
    pub(super) holding_access_exclusive: bool,
    /// Constraints added with NOT VALID that can be validated later: (schema, table, constraint_name)
    not_valid_constraints: ConstraintNames,
    /// Tables holding ACCESS EXCLUSIVE locks in this transaction (for wide lock window detection)
    pub(super) access_exclusive_tables: QualifiedNames,
    /// Those of them whose partitions may be locked too, by an `ALTER TABLE` that does more than
    /// attach or detach one
    pub(super) access_exclusive_trees: QualifiedNames,
}

// The parser folds unquoted names to lower case, so names are compared exactly: `"Users"` and
// `users` are different tables.
impl Locks {
    pub(super) fn has_not_valid_constraint(
        &self,
        table: &protobuf::RangeVar,
        name: &str,
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        let (schema, table) = catalog.relation_name_of(table, search_path);
        self.not_valid_constraints.contains(&schema, &table, name)
    }

    pub(super) fn has_created_relation(
        &self,
        relation: &protobuf::RangeVar,
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        let (schema, name) = catalog.relation_name_of(relation, search_path);
        self.has_created_object(&schema, &name)
    }

    pub(super) fn has_created_objects(&self) -> bool {
        !self.created_objects.is_empty()
    }

    pub(super) fn has_created_object(&self, schema: &str, name: &str) -> bool {
        self.created_objects.contains(schema, name)
    }

    pub(super) fn is_dangerous_lock_stmt(
        &self,
        stmt: &NodeEnum,
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        let is_created = |relation: &protobuf::RangeVar| {
            let name = QualifiedName::of_range_var(relation);
            self.locks_only_created(name, catalog, search_path)
        };
        match stmt {
            NodeEnum::AlterTableStmt(_) | NodeEnum::IndexStmt(_) => self
                .table_locks(stmt, catalog, search_path)
                .iter()
                .any(|lock| lock.mode.blocks_writes()),
            NodeEnum::DropStmt(s) => {
                matches!(
                    s.remove_type(),
                    ObjectType::ObjectTable | ObjectType::ObjectIndex | ObjectType::ObjectMatview
                ) && (s.behavior() == DropBehavior::DropCascade
                    || !s.objects.iter().all(|object| match &object.node {
                        Some(NodeEnum::List(name)) => {
                            QualifiedName::of(&name.items).is_some_and(|name| {
                                self.drops_only_created(name, catalog, search_path)
                            })
                        }
                        _ => false,
                    }))
            }
            NodeEnum::TruncateStmt(s) => {
                s.behavior() == DropBehavior::DropCascade
                    || !s.relations.iter().all(|relation| match &relation.node {
                        Some(NodeEnum::RangeVar(relation)) => is_created(relation),
                        _ => false,
                    })
            }
            NodeEnum::VacuumStmt(s) => s.is_full(),
            NodeEnum::ReindexStmt(s) => {
                !s.is_concurrent() && !s.relation.as_ref().is_some_and(is_created)
            }
            NodeEnum::RenameStmt(s) => {
                s.relation.is_some() && !s.relation.as_ref().is_some_and(is_created)
            }
            NodeEnum::RefreshMatViewStmt(s) => {
                !s.concurrent && !s.relation.as_ref().is_some_and(is_created)
            }
            _ => false,
        }
    }

    /// Whether a statement on the relation or index `name` only locks tables that this transaction
    /// created, which no other session can see: the table, that of an index, and its partitions and
    /// inheritance children.
    fn locks_only_created(
        &self,
        name: QualifiedName,
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        self.has_created_objects()
            && catalog
                .locked_relation(name, search_path)
                .is_some_and(|table| {
                    let mut tree = catalog.relation_tree(table).into_iter();
                    tree.all(|(schema, name)| self.has_created_object(&schema, &name))
                })
    }

    /// Whether dropping the relation or index `name` only locks tables that this transaction
    /// created. Unlike other statements, it also locks the tables that a foreign key references and
    /// the partitioned table of a partition ([`RemoveTriggerById`], [`heap_drop_with_catalog`]).
    ///
    /// [`RemoveTriggerById`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/trigger.c#L1291
    /// [`heap_drop_with_catalog`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/heap.c#L1784
    fn drops_only_created(
        &self,
        name: QualifiedName,
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        self.locks_only_created(name, catalog, search_path)
            && catalog
                .locked_relation(name, search_path)
                .is_some_and(|table| {
                    catalog
                        .parents(&table)
                        .all(|(schema, name)| self.has_created_object(schema, name))
                        && catalog
                            .relation_tree(table)
                            .iter()
                            .all(|(schema, name)| !self.references_existing.contains(schema, name))
                })
    }

    /// The locks that the statement takes on tables that this transaction didn't create, see
    /// [`relation_locks`].
    pub(super) fn table_locks(
        &self,
        stmt: &NodeEnum,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Vec<TableLock> {
        relation_locks(stmt)
            .into_iter()
            .filter_map(|(mode, relation)| {
                let (schema, name) = catalog.relation_name_of(relation, search_path);
                (!self.has_created_object(&schema, &name)).then_some(TableLock {
                    mode,
                    schema,
                    name,
                })
            })
            .collect()
    }

    /// Forgets the state of the transaction that ended.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Forgets the locks and the unvalidated constraints of a statement that committed on its
    /// own. Tables created before are still new.
    pub(super) fn release(&mut self) {
        self.holding_access_exclusive = false;
        self.access_exclusive_tables.clear();
        self.access_exclusive_trees.clear();
        self.not_valid_constraints.clear();
    }

    /// Applies a statement. `catalog` is the catalog after the statement, which knows where
    /// the statement created its objects, and whether `IF NOT EXISTS` skipped them.
    pub(super) fn apply(&mut self, stmt: &NodeEnum, catalog: &Catalog, search_path: &[String]) {
        let name_of =
            |relation: &protobuf::RangeVar| catalog.relation_name_of(relation, search_path);
        let created = |relation: &protobuf::RangeVar| {
            if catalog.skipped_existing() {
                return None;
            }
            catalog.relation_creation_key(relation, search_path)
        };
        match stmt {
            NodeEnum::CreateStmt(s) => {
                if let Some((schema, name)) = s.relation.as_ref().and_then(created) {
                    self.created_objects.insert(schema.clone(), name.clone());
                    if self.references_existing(&s.table_elts, catalog, search_path) {
                        self.references_existing.insert(schema, name);
                    }
                }
            }
            // An index is in the schema of its table.
            NodeEnum::IndexStmt(s) => {
                if !s.idxname.is_empty()
                    && !catalog.skipped_existing()
                    && let Some(r) = &s.relation
                {
                    let (schema, _) = name_of(r);
                    self.created_objects.insert(schema, s.idxname.clone());
                }
            }
            NodeEnum::CreateTableAsStmt(s) => {
                if let Some((schema, name)) = s
                    .into
                    .as_ref()
                    .and_then(|into| into.rel.as_ref())
                    .and_then(created)
                {
                    self.created_objects.insert(schema, name);
                }
            }
            NodeEnum::AlterTableStmt(s) => {
                // `ALTER TABLE ONLY` doesn't lock the partitions.
                if let Some(r) = s.relation.as_ref().filter(|r| r.inh)
                    && alter_table_lock(s) == LockMode::AccessExclusive
                    && !s.cmds.iter().all(only_moves_partition)
                {
                    let (schema, table) = name_of(r);
                    self.access_exclusive_trees.insert(schema, table);
                }
                if let Some(r) = &s.relation {
                    let (schema, table) = name_of(r);
                    self.add_not_valid_constraints(s, &schema, &table);
                    if self.has_created_object(&schema, &table)
                        && s.commands().any(|command| {
                            command.def.as_deref().is_some_and(|definition| {
                                self.references_existing(
                                    std::slice::from_ref(definition),
                                    catalog,
                                    search_path,
                                )
                            })
                        })
                    {
                        self.references_existing.insert(schema, table);
                    }
                }
                for lock in self.table_locks(stmt, catalog, search_path) {
                    if lock.mode != LockMode::AccessExclusive {
                        continue;
                    }
                    self.holding_access_exclusive = true;
                    self.access_exclusive_tables.insert(lock.schema, lock.name);
                }
            }
            NodeEnum::RenameStmt(s) => {
                let renames_relation = matches!(
                    s.rename_type(),
                    ObjectType::ObjectTable
                        | ObjectType::ObjectView
                        | ObjectType::ObjectMatview
                        | ObjectType::ObjectIndex
                );
                if renames_relation && let Some(relation) = &s.relation {
                    self.move_created(relation, catalog, search_path, |(schema, _)| {
                        (schema, s.newname.clone())
                    });
                }
            }
            NodeEnum::AlterObjectSchemaStmt(s) => {
                if let Some(relation) = &s.relation {
                    self.move_created(relation, catalog, search_path, |(_, name)| {
                        (s.newschema.clone(), name)
                    });
                }
            }
            _ => {}
        }
    }

    /// Renames a relation or index that this transaction created and the statement moved, so that
    /// it stays new.
    fn move_created(
        &mut self,
        relation: &protobuf::RangeVar,
        catalog: &Catalog,
        search_path: &[String],
        moved: impl Fn((String, String)) -> (String, String),
    ) {
        let is_created = |schema: &str, name: &str| self.has_created_object(schema, name);
        let Some(old) = catalog.moved_relation_name(relation, search_path, is_created) else {
            return;
        };
        let new = moved(old.clone());
        self.references_existing.rename(&old, new.clone());
        self.created_objects.rename(&old, new);
    }

    /// Whether the column definitions and constraints of a new table have a foreign key to a table
    /// that this transaction didn't create.
    fn references_existing(
        &self,
        definitions: &[protobuf::Node],
        catalog: &Catalog,
        search_path: &[String],
    ) -> bool {
        let is_existing = |constraint: &protobuf::Constraint| {
            constraint.contype() == protobuf::ConstrType::ConstrForeign
                && constraint.pktable.as_ref().is_none_or(|table| {
                    let (schema, name) = catalog.relation_name_of(table, search_path);
                    !self.has_created_object(&schema, &name)
                })
        };
        definitions.iter().any(|definition| match &definition.node {
            Some(NodeEnum::Constraint(constraint)) => is_existing(constraint),
            Some(NodeEnum::ColumnDef(column)) => {
                column.constraints.iter().any(|constraint| {
                    matches!(&constraint.node, Some(NodeEnum::Constraint(constraint)) if is_existing(constraint))
                })
            }
            _ => false,
        })
    }

    fn add_not_valid_constraints(
        &mut self,
        stmt: &protobuf::AlterTableStmt,
        schema: &str,
        table: &str,
    ) {
        for cmd in stmt.commands() {
            if cmd.subtype() == protobuf::AlterTableType::AtAddConstraint
                && let Some(NodeEnum::Constraint(c)) = cmd.definition()
                && c.skip_validation
                // A NOT ENFORCED constraint (Postgres 18) is NOT VALID too, but can't be validated.
                // Only CHECK and FOREIGN KEY constraints can be NOT ENFORCED; the parser leaves
                // `is_enforced` false for the others, e.g. NOT NULL ... NOT VALID.
                && (c.is_enforced
                    || !matches!(
                        c.contype(),
                        protobuf::ConstrType::ConstrCheck | protobuf::ConstrType::ConstrForeign
                    ))
                && !c.conname.is_empty()
            {
                self.not_valid_constraints.insert(
                    schema.to_owned(),
                    table.to_owned(),
                    c.conname.clone(),
                );
            }
        }
    }
}

/// Whether the command of an `ALTER TABLE` attaches or detaches a partition, which locks no other
/// partition.
fn only_moves_partition(cmd: &protobuf::Node) -> bool {
    matches!(
        &cmd.node,
        Some(NodeEnum::AlterTableCmd(cmd)) if matches!(
            cmd.subtype(),
            protobuf::AlterTableType::AtAttachPartition | protobuf::AlterTableType::AtDetachPartition
        )
    )
}
