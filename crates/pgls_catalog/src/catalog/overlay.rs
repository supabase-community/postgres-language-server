//! The changes that statements are made of: defining, moving, and dropping relations, types,
//! functions, and schemas in the overlay.

use std::sync::Arc;

use crate::{FunctionSignature, Generated, Identity, OperatorInfo};
use pgls_query::QualifiedName;
use pgls_query::{Node, NodeEnum, NodeRef, protobuf};
use rustc_hash::FxHashSet;

use super::{Catalog, Entry, Key, KeyRef, explicit_schemas, key};
use crate::lookup::{
    ColumnInfo, FunctionInfo, FunctionKind, IndexInfo, Lookup, Origin, RelationInfo, RelationKind,
    TypeInfo,
};

/// The commutator or negator that [`Catalog::other_operator`] finds.
pub(super) enum OtherOperator {
    /// An operator that exists. It may be the new operator itself, as the shell it fills in.
    Existing(OperatorInfo),
    /// The shell operator it made.
    Shell(OperatorInfo),
    /// The new operator itself, which doesn't exist yet.
    Itself,
    /// We don't know whether it exists. The operators became incomplete.
    Unknown,
}

impl Catalog {
    // ----- names of new objects -----

    /// The schema an unqualified object is created in: the first existing schema of the search
    /// path. Like Postgres' [`preprocessNamespacePath`], this skips the schemas that the user has
    /// no privileges on, unless the file creates them.
    ///
    /// [`preprocessNamespacePath`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4110
    pub(super) fn creation_schema(&self, schema: Option<&str>, search_path: &[String]) -> String {
        if let Some(schema) = schema {
            return schema.to_owned();
        }
        explicit_schemas(search_path)
            .find(|schema| match self.schema(schema) {
                Lookup::Found(()) => true,
                Lookup::Unknown => !self.is_hidden_schema(schema),
                Lookup::Missing => false,
            })
            .unwrap_or_else(|| "public".into())
    }

    /// Where a new object with `name` is created. A catalog name is ignored, like in
    /// [`QualifiedName::of`].
    pub(super) fn creation_key(&self, name: QualifiedName, search_path: &[String]) -> Key {
        (
            self.creation_schema(name.schema, search_path),
            name.name.to_owned(),
        )
    }

    /// The key of a new relation. Temporary relations live in `pg_temp`. Unlike
    /// [`Catalog::relation_name_of`], this doesn't depend on the relations that exist: a
    /// temporary table with the name doesn't capture a new permanent table. `None` for system
    /// catalogs, where Postgres rejects new relations ([`heap_create`]).
    ///
    /// [`heap_create`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/heap.c#L285
    pub(crate) fn relation_creation_key(
        &self,
        range_var: &protobuf::RangeVar,
        search_path: &[String],
    ) -> Option<Key> {
        let name = QualifiedName::of_range_var(range_var);
        if range_var.relpersistence == "t" {
            return Some(key("pg_temp", name.name));
        }
        let key = self.creation_key(name, search_path);
        (key.0 != "pg_catalog").then_some(key)
    }

    /// The relation that is already where `CREATE TABLE`, `CREATE TABLE AS` or `SELECT INTO`
    /// would create `range_var`. With `IF NOT EXISTS`, Postgres skips the statement unless this
    /// is [`Lookup::Missing`] ([`transformCreateStmt`], [`CreateTableAsRelExists`]).
    ///
    /// [`transformCreateStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_utilcmd.c#L164
    /// [`CreateTableAsRelExists`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/createas.c#L393
    pub fn relation_at_creation(
        &self,
        range_var: &protobuf::RangeVar,
        search_path: &[String],
    ) -> Lookup<RelationInfo> {
        match self.relation_creation_key(range_var, search_path) {
            Some((schema, name)) => self.relation_in(&schema, &name),
            // Postgres rejects new relations in `pg_catalog`.
            None => Lookup::Unknown,
        }
    }

    // ----- schemas -----

    pub(super) fn drop_schema(&mut self, name: &str) {
        self.schemas.insert(name.to_owned(), false);
        self.dropped_schemas.insert(name.to_owned());
        self.renamed_schemas.remove(name);
        self.relations.retain(|(schema, _), _| schema != name);
        self.types.remove_schema(name);
        self.functions.retain(|(schema, _), _| schema != name);
        self.operators.retain(|(schema, _), _| schema != name);
        self.indexes.retain(|(schema, _), _| schema != name);
    }

    /// Renames a schema, like [`RenameSchema`]. Its objects follow it: the database's through
    /// [`Catalog::renamed_schemas`], in O(1), and the file's by moving their entries, in
    /// O(objects of the file). Postgres rejects the rename of a schema that doesn't exist, and to
    /// a name that does, which change nothing. System schemas and names, and schemas we don't
    /// know about, aren't followed.
    ///
    /// [`RenameSchema`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/schemacmds.c#L249
    pub(super) fn rename_schema(&mut self, old: &str, new: &str) {
        if old.starts_with("pg_") || new.starts_with("pg_") {
            self.tainted = true;
            return;
        }
        match (self.schema(old), self.schema(new)) {
            (Lookup::Found(()), Lookup::Missing) => {}
            (Lookup::Missing, _) | (_, Lookup::Found(())) => return,
            _ => {
                self.tainted = true;
                return;
            }
        }
        let database_schema = self.base_for(old).map(|(_, schema)| schema.to_owned());
        self.schemas.insert(old.to_owned(), false);
        self.schemas.insert(new.to_owned(), true);
        self.dropped_schemas.insert(old.to_owned());
        self.renamed_schemas.remove(old);
        if let Some(database_schema) = database_schema {
            self.renamed_schemas.insert(new.to_owned(), database_schema);
        }

        self.relations.move_schema(old, new, |entry| {
            entry.change(|relation| new.clone_into(&mut relation.schema));
        });
        self.types.move_schema(old, new);
        self.dropped_types.move_schema(old, new);
        self.indexes.move_schema(old, new, |entry| {
            entry.change(|index| new.clone_into(&mut index.schema));
        });
        self.functions.move_schema(old, new, |entry| {
            entry.change(|overloads| {
                for overload in overloads {
                    new.clone_into(&mut Arc::make_mut(overload).schema);
                }
            });
        });
        self.operators.move_schema(old, new, |entry| {
            entry.change(|operators| {
                for operator in operators {
                    new.clone_into(&mut operator.schema);
                }
            });
        });
        self.children.move_schema(old, new);
        self.children_with_own_columns.move_schema(old, new);
        self.dependents.move_schema(old, new);
    }

    // ----- relations -----

    /// Stores a relation and its row type.
    pub(super) fn define_relation(&mut self, relation: RelationInfo) {
        let key = key(&relation.schema, &relation.name);
        if relation.kind != RelationKind::Other {
            self.types.insert(
                key.clone(),
                Entry::defined(TypeInfo {
                    origin: Origin::File,
                    id: Some(
                        self.types
                            .get(&key)
                            .and_then(|entry| match entry {
                                Entry::Defined(existing) => existing.id.clone(),
                                _ => None,
                            })
                            .unwrap_or_else(|| self.allocate_type_id()),
                    ),
                    ..relation.row_type()
                }),
            );
            self.ensure_array_type(&relation.schema, &relation.name, None);
        }
        self.relations.insert(key, Entry::defined(relation));
    }

    pub(super) fn mark_relation_unknown(&mut self, key: Key) {
        self.types.insert(key.clone(), Entry::Unknown);
        self.relations.insert(key, Entry::Unknown);
    }

    /// Handles `IF NOT EXISTS` for a new relation. Returns `true` if the statement is a no-op.
    pub(super) fn skip_existing_relation(&mut self, key: &Key, if_not_exists: bool) -> bool {
        if !if_not_exists {
            return false;
        }
        match self.relation_in(&key.0, &key.1) {
            Lookup::Found(_) => {
                self.skipped_existing = true;
                true
            }
            Lookup::Unknown => {
                self.mark_relation_unknown(key.clone());
                true
            }
            Lookup::Missing => false,
        }
    }

    /// Whether a relation inherits columns from another, as an inheritance child or a partition.
    pub(super) fn is_inheritance_child(&self, relation: &RelationInfo) -> bool {
        let key = key(&relation.schema, &relation.name);
        self.children
            .values()
            .any(|children| children.contains(&key))
            || self
                .base_for(&relation.schema)
                .is_some_and(|(base, schema)| base.is_inheritance_child(schema, &relation.name))
    }

    /// Whether partitions inherit the identity of their partitioned table's columns, and follow
    /// its identity changes. Partitions do since Postgres 17 ([`MergeAttributes`]). `None` when
    /// the server version isn't known.
    ///
    /// [`MergeAttributes`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L2798
    pub(super) fn partitions_inherit_identity(&self) -> Option<bool> {
        self.server_version_num().map(|version| version >= 170_000)
    }

    /// Changes the columns of a relation and of its inheritance children and partitions.
    /// `change` gets the catalog to look types up in, the columns, and whether the relation is a
    /// child or partition of `relation`.
    pub(super) fn change_columns(
        &mut self,
        relation: &RelationInfo,
        change: impl Fn(&Catalog, &mut Option<Vec<ColumnInfo>>, bool),
    ) {
        // Column changes of a database table also change its children in the database.
        if self.is_database_relation(relation) {
            self.database_columns_changed = true;
        }

        let root = key(&relation.schema, &relation.name);
        for key in self.with_descendants(root.clone()) {
            let Some(mut relation) = self.relation_in(&key.0, &key.1).found() else {
                continue;
            };
            change(self, &mut relation.columns, key != root);
            relation.origin = Origin::File;
            self.define_relation(relation);
        }
    }

    /// A relation and its inheritance children and partitions created or attached by the file,
    /// recursively, each once.
    pub(super) fn with_descendants(&self, root: Key) -> Vec<Key> {
        let mut seen = FxHashSet::default();
        let mut pending = vec![root];
        let mut keys = Vec::new();
        while let Some(key) = pending.pop() {
            if !seen.insert(key.clone()) {
                continue;
            }
            if let Some(children) = self.children.get(&key) {
                pending.extend(children.iter().cloned());
            }
            keys.push(key);
        }
        keys
    }

    /// The descendants of a relation that keep a column it drops: the inheritance children
    /// whose column is also their own or inherited from another parent, and their own
    /// descendants ([`ATExecDropColumn`]). We don't know which columns those are, so these are
    /// all children in [`Catalog::children_with_own_columns`] and their descendants.
    ///
    /// [`ATExecDropColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L9419
    pub(super) fn descendants_keeping_dropped_columns(&self, root: &Key) -> FxHashSet<Key> {
        self.with_descendants(root.clone())
            .into_iter()
            .filter(|child| child != root && self.children_with_own_columns.contains(child))
            .flat_map(|child| self.with_descendants(child))
            .collect()
    }

    /// Drops a relation, like [`RemoveRelations`]. The partitions of a partitioned table are
    /// dropped with it, and with `cascade` also inheritance children and the views that use it.
    /// Those of the file become unknown, since a query may name a `WITH` query instead of the
    /// relation. Which partitions, children and views of the database depend on a database
    /// relation isn't known, so the columns of all of them become unknown.
    ///
    /// Cost: O(descendants and dependents, times the edges between the relations of the file).
    ///
    /// [`RemoveRelations`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L1547
    pub(super) fn drop_relation(&mut self, relation: &RelationInfo, cascade: bool) {
        let root = key(&relation.schema, &relation.name);
        let drops_children = cascade || relation.kind == RelationKind::PartitionedTable;
        let is_database_relation = self.is_database_relation(relation);
        if drops_children && is_database_relation {
            self.database_children_dropped = true;
            self.mark_database_child_indexes_unknown();
        }
        self.database_views_dropped |= cascade && is_database_relation;

        let dropped = if drops_children {
            self.with_descendants(root)
        } else {
            vec![root]
        };
        if cascade {
            for relation in &dropped {
                self.drop_dependents(relation);
            }
        }
        // Only a table has children, which are tables too.
        let kind = relation.kind;
        for relation in dropped {
            self.drop_table_indexes(&relation.0, &relation.1);
            self.forget_edges(&relation, kind);
            // A sequence has no row type, but a type may have its name.
            if kind != RelationKind::Other {
                self.drop_type(relation.clone());
            }
            self.relations.insert(relation, Entry::Dropped);
        }
    }

    /// Makes the views and typed tables of the file that depend on `object` unknown, and those that
    /// depend on them: `CASCADE` drops them with it.
    pub(super) fn drop_dependents(&mut self, object: &Key) {
        let mut seen = FxHashSet::default();
        let mut pending = self.dependents.get(object).cloned().unwrap_or_default();
        while let Some(dependent) = pending.pop() {
            if !seen.insert(dependent.clone()) {
                continue;
            }
            for edges in [&self.dependents, &self.children] {
                pending.extend(edges.get(&dependent).into_iter().flatten().cloned());
            }
            for index in self.table_indexes(&dependent.0, &dependent.1) {
                self.indexes
                    .insert(key(&index.schema, &index.name), Entry::Unknown);
            }
            let array = self
                .type_in(&dependent.0, &dependent.1)
                .found()
                .and_then(|row_type| self.array_type(&row_type));
            if let Some(array) = array {
                self.types
                    .insert(key(&array.schema, &array.name), Entry::Unknown);
            }
            self.mark_relation_unknown(dependent);
        }
    }

    /// Records that the view `view` uses the relations that `query` names, so that `CASCADE` drops
    /// it with them. What an earlier view of the name used stays recorded, which can only make
    /// this one unknown.
    pub(super) fn add_view_dependencies(
        &mut self,
        view: &Key,
        query: Option<&Node>,
        search_path: &[String],
    ) {
        let query = query.and_then(|query| query.node.as_ref());
        for node in query.into_iter().flat_map(NodeEnum::iter) {
            if let NodeRef::RangeVar(range_var) = node
                && let Some(used) = self.relation_of(range_var, search_path).found()
            {
                self.dependents
                    .push(key(&used.schema, &used.name), view.clone());
            }
        }
    }

    /// The typed tables of the file with the composite type.
    pub(super) fn typed_tables(&self, type_key: &Key) -> Vec<RelationInfo> {
        self.dependents
            .get(type_key)
            .into_iter()
            .flatten()
            .filter_map(|(schema, name)| self.relation_in(schema, name).found())
            .collect()
    }

    /// Removes the inheritance edges and dependents of a dropped relation, so that a relation that
    /// reuses its name doesn't inherit them. A view stays a dependent of what it used, see
    /// [`Catalog::add_view_dependencies`].
    fn forget_edges(&mut self, relation: &Key, kind: RelationKind) {
        self.children.remove_list(relation);
        self.children.remove_everywhere(relation);
        self.children_with_own_columns.remove(relation);
        self.dependents.remove_list(relation);
        if !matches!(kind, RelationKind::View | RelationKind::MaterializedView) {
            self.dependents.remove_everywhere(relation);
        }
    }

    fn is_database_relation(&self, relation: &RelationInfo) -> bool {
        self.base_for(&relation.schema)
            .is_some_and(|(base, schema)| base.relation(schema, &relation.name).is_some())
    }

    /// The partitions and inheritance children of the database, by their names in the file.
    fn database_inheritance_children(&self) -> Vec<Key> {
        self.base
            .iter()
            .flat_map(|base| base.inheritance_children())
            .filter_map(|(schema, name)| Some(key(self.file_schema(schema)?, name)))
            .collect()
    }

    /// Moves a relation to a new schema or name. If the catalog doesn't know whether it exists,
    /// like a foreign table of the database, the target becomes unknown.
    pub(super) fn move_relation(
        &mut self,
        range_var: &protobuf::RangeVar,
        new_schema: Option<&str>,
        new_name: Option<&str>,
        search_path: &[String],
    ) {
        let mut relation = match self.relation_of(range_var, search_path) {
            Lookup::Found(relation) => relation,
            Lookup::Missing => return,
            Lookup::Unknown => {
                let name = QualifiedName::of_range_var(range_var);
                // It may be in any of the schemas that may have it.
                let schemas: Vec<String> = match (new_schema, name.schema) {
                    (Some(schema), _) | (None, Some(schema)) => vec![schema.to_owned()],
                    (None, None) => super::relation_search_path(search_path)
                        .filter(|schema| !self.relation_in(schema, name.name).is_missing())
                        .collect(),
                };
                for schema in schemas {
                    let target = key(&schema, new_name.unwrap_or(name.name));
                    if self.relation_in(&target.0, &target.1).is_missing() {
                        self.mark_relation_unknown(target);
                    }
                }
                return;
            }
        };
        let old_key = key(&relation.schema, &relation.name);
        if let Some(schema) = new_schema {
            relation.schema = schema.to_owned();
        }
        if let Some(name) = new_name {
            relation.name = name.to_owned();
        }
        relation.origin = Origin::File;

        self.relations.insert(old_key.clone(), Entry::Dropped);
        if relation.kind != RelationKind::Other {
            let old_type = self.types.get(&old_key).and_then(|entry| match entry {
                Entry::Defined(info) => Some(TypeInfo::clone(info)),
                _ => None,
            });
            let array_info = old_type.as_ref().and_then(|info| self.array_type(info));
            self.drop_type(old_key.clone());
            if let Some(mut info) = old_type {
                info.schema = relation.schema.clone();
                info.name = relation.name.clone();
                self.types
                    .insert(key(&info.schema, &info.name), Entry::defined(info.clone()));
                if let Some(mut array) = array_info {
                    array.schema = relation.schema.clone();
                    array.name = format!("_{}", relation.name);
                    self.types
                        .insert(key(&array.schema, &array.name), Entry::defined(array));
                }
            }
        }
        // The inheritance and the views that use it follow the relation.
        let new_key = key(&relation.schema, &relation.name);
        self.children.move_list(&old_key, new_key.clone());
        self.children.rename_everywhere(&old_key, &new_key);
        self.dependents.move_list(&old_key, new_key.clone());
        self.dependents.rename_everywhere(&old_key, &new_key);
        if self.children_with_own_columns.remove(&old_key) {
            self.children_with_own_columns.insert(new_key);
        }
        // The indexes stay on the table, and in its schema.
        for mut index in self.table_indexes(&old_key.0, &old_key.1) {
            self.indexes
                .insert(key(&index.schema, &index.name), Entry::Dropped);
            index.schema = relation.schema.clone();
            index.table = relation.name.clone();
            index.origin = Origin::File;
            self.indexes
                .insert(key(&index.schema, &index.name), Entry::defined(index));
        }
        self.define_relation(relation);
    }

    // ----- indexes -----

    /// The indexes known to be on a table.
    fn table_indexes(&self, schema: &str, table: &str) -> Vec<IndexInfo> {
        let mut indexes: Vec<IndexInfo> = self
            .indexes
            .values()
            .filter_map(|entry| match entry {
                Entry::Defined(index) if index.schema == schema && index.table == table => {
                    Some(IndexInfo::clone(index))
                }
                _ => None,
            })
            .collect();
        if let Some((base, database_schema)) = self.base_for(schema) {
            indexes.extend(
                base.table_indexes(database_schema, table)
                    .filter(|index| {
                        !self
                            .indexes
                            .contains_key(&(schema, &index.name) as &dyn KeyRef)
                    })
                    .map(|index| {
                        let mut index = index.clone();
                        schema.clone_into(&mut index.schema);
                        index
                    }),
            );
        }
        indexes
    }

    /// Drops the indexes on a table that is dropped.
    pub(super) fn drop_table_indexes(&mut self, schema: &str, table: &str) {
        for index in self.table_indexes(schema, table) {
            self.indexes
                .insert(key(&index.schema, &index.name), Entry::Dropped);
        }
    }

    /// Dropping a column drops the indexes that use it, since [`index_create`] makes them depend
    /// on it, and so does dropping the column from the inheritance children and partitions
    /// ([`ATExecDropColumn`]). Indexes whose columns we don't know become unknown, and so do the
    /// indexes of all children in the database, since we don't know which tables they inherit
    /// from. The indexes of children that may keep the column become unknown too, see
    /// [`Catalog::descendants_keeping_dropped_columns`]. With `cascade`, Postgres also drops the
    /// generated columns whose expression uses the column. We don't know which those are, so the
    /// indexes that use a generated column become unknown. With `may_fail`, Postgres may reject
    /// or skip the statement, so the indexes that use the column become unknown instead of
    /// dropped.
    ///
    /// [`index_create`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/index.c#L1132
    /// [`ATExecDropColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L9291
    pub(super) fn drop_column_indexes(
        &mut self,
        relation: &RelationInfo,
        column: &str,
        recurse: bool,
        cascade: bool,
        may_fail: bool,
    ) {
        let root = key(&relation.schema, &relation.name);
        let (tables, keeping) = if recurse {
            (
                self.with_descendants(root.clone()),
                self.descendants_keeping_dropped_columns(&root),
            )
        } else {
            (vec![root], FxHashSet::default())
        };
        for table in tables {
            let may_keep = may_fail || keeping.contains(&table);
            // The columns that CASCADE may drop with the column. `None` if we don't know them.
            let generated: Option<Vec<String>> = if cascade {
                self.relation_in(&table.0, &table.1)
                    .found()
                    .and_then(|relation| relation.columns)
                    .map(|columns| {
                        columns
                            .into_iter()
                            .filter(|known| known.generated.is_generated())
                            .map(|known| known.name)
                            .collect()
                    })
            } else {
                Some(Vec::new())
            };
            for index in self.table_indexes(&table.0, &table.1) {
                let entry = match (&index.columns, &generated) {
                    (Some(columns), _) if columns.iter().any(|name| name == column) => {
                        if may_keep {
                            Entry::Unknown
                        } else {
                            Entry::Dropped
                        }
                    }
                    (Some(columns), Some(generated))
                        if !columns.iter().any(|name| generated.contains(name)) =>
                    {
                        continue;
                    }
                    _ => Entry::Unknown,
                };
                self.indexes.insert(key(&index.schema, &index.name), entry);
            }
        }
        if recurse && self.is_database_relation(relation) {
            self.mark_database_child_indexes_unknown();
        }
    }

    /// Makes the indexes of all partitions and inheritance children of the database unknown.
    fn mark_database_child_indexes_unknown(&mut self) {
        for (schema, table) in self.database_inheritance_children() {
            for index in self.table_indexes(&schema, &table) {
                self.indexes
                    .insert(key(&index.schema, &index.name), Entry::Unknown);
            }
        }
    }

    /// Renaming a column renames it in the indexes that use it, on the table and on the
    /// inheritance children and partitions that it is renamed in too ([`renameatt`]).
    ///
    /// [`renameatt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L4018
    pub(super) fn rename_index_column(
        &mut self,
        relation: &RelationInfo,
        old_name: &str,
        new_name: &str,
    ) {
        for (schema, table) in self.with_descendants(key(&relation.schema, &relation.name)) {
            for mut index in self.table_indexes(&schema, &table) {
                let Some(columns) = index.columns.as_mut() else {
                    continue;
                };
                if !columns.iter().any(|name| name == old_name) {
                    continue;
                }
                for name in columns.iter_mut().filter(|name| *name == old_name) {
                    *name = new_name.to_owned();
                }
                index.origin = Origin::File;
                self.indexes
                    .insert(key(&index.schema, &index.name), Entry::defined(index));
            }
        }
    }

    /// Makes an index unknown, unless it is known to be missing: a statement may have renamed or
    /// dropped it.
    pub(super) fn mark_index_unknown(&mut self, schema: &str, name: &str) {
        if !self.index_in(schema, name).is_missing() {
            self.indexes.insert(key(schema, name), Entry::Unknown);
        }
    }

    /// Dropping the index of a partitioned table also drops the indexes of the partitions that
    /// are attached to it, since they depend on it ([`IndexSetParentIndex`]). We don't know which
    /// they are, so the indexes of all partitions and inheritance children become unknown.
    ///
    /// [`IndexSetParentIndex`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/indexcmds.c#L4463
    pub(super) fn drop_partition_indexes(&mut self) {
        let children: Vec<Key> = self
            .children
            .values()
            .flatten()
            .cloned()
            .chain(self.database_inheritance_children())
            .collect();
        for (schema, table) in children {
            for index in self.table_indexes(&schema, &table) {
                self.indexes
                    .insert(key(&index.schema, &index.name), Entry::Unknown);
            }
        }
    }

    /// Renames an index. If we can't tell which index it is, we no longer know which indexes
    /// are missing.
    pub(super) fn rename_index(
        &mut self,
        range_var: &protobuf::RangeVar,
        new_name: &str,
        search_path: &[String],
    ) {
        let name = QualifiedName::of_range_var(range_var);
        let index = match self.index(name.schema, name.name, search_path) {
            Lookup::Found(index) => index,
            Lookup::Missing => return,
            Lookup::Unknown => {
                self.indexes_incomplete = true;
                return;
            }
        };
        self.move_index(index, new_name);
    }

    /// Gives an index a new name in its schema.
    pub(super) fn move_index(&mut self, mut index: IndexInfo, new_name: &str) {
        self.indexes
            .insert(key(&index.schema, &index.name), Entry::Dropped);
        index.name = new_name.to_owned();
        index.origin = Origin::File;
        self.indexes
            .insert(key(&index.schema, &index.name), Entry::defined(index));
    }

    // ----- types -----

    pub(super) fn define_type(
        &mut self,
        name: QualifiedName,
        attributes: Option<Vec<ColumnInfo>>,
        search_path: &[String],
    ) {
        let (schema, name) = self.creation_key(name, search_path);
        self.define_type_with_metadata(
            schema,
            name,
            attributes,
            crate::TypeKind::Composite,
            'C',
            None,
        );
    }

    /// Defines a type and its array type. A shell type that it fills in keeps its identity, which
    /// the signatures of the input and output functions refer to ([`TypeCreate`]).
    ///
    /// [`TypeCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_type.c#L195
    pub(super) fn define_type_with_metadata(
        &mut self,
        schema: String,
        name: String,
        attributes: Option<Vec<ColumnInfo>>,
        kind: crate::TypeKind,
        category: char,
        base: Option<crate::typing::TypeId>,
    ) {
        let type_key = key(&schema, &name);
        let id = self
            .type_in(&schema, &name)
            .found()
            .filter(|existing| existing.kind == Some(crate::TypeKind::Pseudo))
            .and_then(|shell| shell.id.clone())
            .unwrap_or_else(|| self.allocate_type_id());
        let array_name = format!("_{name}");
        let array_id = self.allocate_type_id();
        self.types.insert(
            type_key,
            Entry::defined(TypeInfo {
                schema: schema.clone(),
                name: name.clone(),
                attributes: attributes.clone(),
                origin: Origin::File,
                id: Some(id.clone()),
                kind: Some(kind),
                category: Some(category),
                preferred: Some(false),
                element: None,
                array: Some(array_id.clone()),
                base,
                relation: None,
            }),
        );
        self.types.insert(
            key(&schema, &array_name),
            Entry::defined(TypeInfo {
                schema,
                name: array_name,
                attributes: None,
                origin: Origin::File,
                id: Some(array_id),
                kind: Some(crate::TypeKind::Base),
                category: Some('A'),
                preferred: Some(false),
                element: Some(id),
                array: None,
                base: None,
                relation: None,
            }),
        );
    }

    fn ensure_array_type(&mut self, schema: &str, name: &str, attributes: Option<Vec<ColumnInfo>>) {
        let row_key = key(schema, name);
        let row_id = self.types.get(&row_key).and_then(|entry| match entry {
            Entry::Defined(info) => info.id.clone(),
            _ => None,
        });
        let Some(row_id) = row_id else {
            return;
        };
        let array_name = format!("_{name}");
        let array_key = key(schema, &array_name);
        let array_id = self
            .types
            .get(&array_key)
            .and_then(|entry| match entry {
                Entry::Defined(info) => info.id.clone(),
                _ => None,
            })
            .unwrap_or_else(|| self.allocate_type_id());
        self.types.set_array(&row_key, array_id.clone());
        self.types.insert(
            array_key,
            Entry::defined(TypeInfo {
                schema: schema.to_owned(),
                name: array_name,
                attributes,
                origin: Origin::File,
                id: Some(array_id),
                kind: Some(crate::TypeKind::Base),
                category: Some('A'),
                preferred: Some(false),
                element: Some(row_id),
                array: None,
                base: None,
                relation: None,
            }),
        );
    }

    /// Applies `change` to a type and marks it as changed by the file, so that its uses are no
    /// longer checked against the database. Postgres rejects changes to the types of system
    /// catalogs, which are left as they are.
    pub(super) fn change_type(
        &mut self,
        name: QualifiedName,
        search_path: &[String],
        change: impl FnOnce(&Self, &mut TypeInfo),
    ) {
        let Some(mut type_info) = self
            .type_(name.schema, name.name, search_path)
            .found()
            .filter(|type_info| type_info.schema != "pg_catalog")
            .map(Arc::unwrap_or_clone)
        else {
            return;
        };
        change(self, &mut type_info);
        type_info.origin = Origin::File;
        let key = key(&type_info.schema, &type_info.name);
        self.types.insert(key, Entry::defined(type_info));
    }

    /// The array type of a type, by its name `_name`. An array type whose name Postgres had to
    /// make unique or shorten isn't found.
    fn array_type(&self, type_info: &TypeInfo) -> Option<TypeInfo> {
        self.type_in(&type_info.schema, &format!("_{}", type_info.name))
            .found()
            .filter(|array| array.element.is_some() && array.element == type_info.id)
            .map(Arc::unwrap_or_clone)
    }

    /// Drops a type and its array type, if there is one.
    pub(super) fn drop_type(&mut self, type_key: Key) {
        let array = self
            .type_in(&type_key.0, &type_key.1)
            .found()
            .and_then(|type_info| self.array_type(&type_info));
        let array_key = array.map(|array| key(&array.schema, &array.name));
        for dropped in std::iter::once(type_key).chain(array_key) {
            self.types.insert(dropped.clone(), Entry::Dropped);
            self.dropped_types.insert(dropped);
        }
    }

    /// Moves a type to a new schema or name, and its array type with it, like
    /// [`RenameTypeInternal`] and [`AlterTypeNamespaceInternal`].
    ///
    /// [`RenameTypeInternal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_type.c#L763
    /// [`AlterTypeNamespaceInternal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/typecmds.c#L4154
    pub(super) fn move_type(
        &mut self,
        name: QualifiedName,
        new_schema: Option<&str>,
        new_name: Option<&str>,
        search_path: &[String],
    ) {
        let Some(mut type_info) = self
            .type_(name.schema, name.name, search_path)
            .found()
            .map(Arc::unwrap_or_clone)
        else {
            return;
        };
        let array = self.array_type(&type_info);
        let old_key = key(&type_info.schema, &type_info.name);
        self.drop_type(old_key.clone());
        if let Some(schema) = new_schema {
            type_info.schema = schema.to_owned();
        }
        if let Some(name) = new_name {
            type_info.name = name.to_owned();
        }
        // Postgres gives the array type another name if a type has this one.
        let array_name = format!("_{}", type_info.name);
        let array = array
            .filter(|_| {
                self.type_in(&type_info.schema, &array_name)
                    .found()
                    .is_none()
            })
            .map(|array| TypeInfo {
                schema: type_info.schema.clone(),
                name: array_name,
                ..array
            });
        self.dependents
            .move_list(&old_key, key(&type_info.schema, &type_info.name));
        for mut moved in std::iter::once(type_info).chain(array) {
            moved.origin = Origin::File;
            self.types
                .insert(key(&moved.schema, &moved.name), Entry::defined(moved));
        }
    }

    // ----- operators -----

    /// The operator with the schema, name and argument types of `operator`, which Postgres
    /// rejects another of.
    pub(super) fn existing_operator(&self, operator: &OperatorInfo) -> Option<&OperatorInfo> {
        let right = operator.right.as_ref()?;
        self.stored_operators(&operator.schema, &operator.name)
            .iter()
            .find(|existing| existing.has_arguments(operator.left.as_ref(), right))
    }

    /// Adds an operator that the file creates. It fills in a shell with its name and argument
    /// types, and keeps the shell's oid, like [`OperatorCreate`]. Postgres rejects it if an
    /// operator that isn't a shell has them: that one stays.
    ///
    /// [`OperatorCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L321
    pub(super) fn add_operator(&mut self, mut operator: OperatorInfo) {
        if self
            .existing_operator(&operator)
            .is_some_and(|existing| existing.result.is_some())
        {
            return;
        }
        let key = key(&operator.schema, &operator.name);
        self.change_operators(key, |operators| {
            match operators
                .iter_mut()
                .find(|existing| existing.is_same_operator(&operator))
            {
                Some(shell) => {
                    operator.oid = shell.oid;
                    *shell = operator;
                }
                None => operators.push(operator),
            }
        });
    }

    /// Removes an operator, by its schema, name and argument types.
    pub(super) fn remove_operator(&mut self, operator: &OperatorInfo) {
        let key = key(&operator.schema, &operator.name);
        self.change_operators(key, |operators| {
            operators.retain(|existing| !existing.is_same_operator(operator));
        });
    }

    /// Changes the operators with a schema and name in place, after copying those of the
    /// database into the overlay the first time.
    fn change_operators(&mut self, key: Key, change: impl FnOnce(&mut Vec<OperatorInfo>)) {
        if !matches!(self.operators.get(&key), Some(Entry::Defined(_))) {
            let operators = self.operators_in(&key.0, &key.1, None);
            self.operators
                .insert(key.clone(), Entry::defined(operators));
        }
        if let Some(entry) = self.operators.get_mut(&key) {
            entry.change(change);
        }
    }

    /// The operator that `DROP OPERATOR` or `ALTER OPERATOR` names. `None` if there is none,
    /// which Postgres rejects, or skips with `IF EXISTS`. If we don't know which operator it is,
    /// the operators become incomplete.
    pub(super) fn named_operator(
        &mut self,
        object: &protobuf::ObjectWithArgs,
        search_path: &[String],
    ) -> Option<OperatorInfo> {
        match self.operator_with_args(object, search_path) {
            Lookup::Found(operator) => Some(operator),
            Lookup::Missing => None,
            Lookup::Unknown => {
                self.operators_incomplete = true;
                None
            }
        }
    }

    /// `ALTER OPERATOR ... SET SCHEMA`, like [`AlterObjectNamespace_internal`]. Postgres rejects
    /// it if the schema doesn't exist or has an operator with the name and argument types, and
    /// moves into or out of a temporary or the TOAST schema ([`CheckSetNamespace`]). It does
    /// nothing if the operator is in the schema.
    ///
    /// [`AlterObjectNamespace_internal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/alter.c#L692
    /// [`CheckSetNamespace`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L3462
    pub(super) fn move_operator(
        &mut self,
        object: &protobuf::ObjectWithArgs,
        new_schema: &str,
        search_path: &[String],
    ) {
        let unmovable =
            |schema: &str| schema.starts_with("pg_temp") || schema.starts_with("pg_toast");
        if unmovable(new_schema) {
            return;
        }
        match self.schema(new_schema) {
            Lookup::Found(()) => {}
            Lookup::Missing => return,
            Lookup::Unknown => {
                self.operators_incomplete = true;
                return;
            }
        }
        let Some(operator) = self.named_operator(object, search_path) else {
            return;
        };
        if unmovable(&operator.schema) {
            return;
        }
        let moved = OperatorInfo {
            schema: new_schema.to_owned(),
            ..operator.clone()
        };
        if self.existing_operator(&moved).is_none() {
            self.remove_operator(&operator);
            self.add_operator(moved);
        }
    }

    /// Finds the commutator or negator of `operator`, which `CREATE OPERATOR` creates, with the
    /// argument types it must have. Makes a shell for it if it doesn't exist, unless it is
    /// `operator` itself. Port of [`get_other_operator`].
    ///
    /// [`get_other_operator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L622
    pub(super) fn other_operator(
        &mut self,
        name: Option<QualifiedName>,
        left: Option<crate::typing::TypeId>,
        right: crate::typing::TypeId,
        operator: &OperatorInfo,
        search_path: &[String],
    ) -> OtherOperator {
        let lookup = match name {
            Some(name) => self.operator(name, left.as_ref(), &right, search_path),
            None => Lookup::Unknown,
        };
        match (lookup, name) {
            (Lookup::Found(other), _) => OtherOperator::Existing(other),
            (Lookup::Missing, Some(name)) => {
                let (schema, name) = self.creation_key(name, search_path);
                let shell = OperatorInfo::shell(schema, name, left, right);
                if shell.is_same_operator(operator) {
                    return OtherOperator::Itself;
                }
                self.add_operator(shell.clone());
                OtherOperator::Shell(shell)
            }
            _ => {
                self.operators_incomplete = true;
                OtherOperator::Unknown
            }
        }
    }

    // ----- functions -----

    /// Adds an overload to the functions with its name.
    pub(super) fn add_function(&mut self, function: FunctionInfo) {
        let key = key(&function.schema, &function.name);
        let entry = match self.functions_in(&key.0, &key.1) {
            Lookup::Found(mut overloads) => {
                // `CREATE OR REPLACE` replaces the overload with the same input types. When
                // the types are not all known, we can't tell, so the overload is added.
                let input_types = function
                    .signature
                    .as_ref()
                    .and_then(FunctionSignature::input_types);
                let replaced = input_types.and_then(|types| {
                    overloads.iter().position(|existing| {
                        let existing = existing
                            .signature
                            .as_ref()
                            .and_then(FunctionSignature::input_types);
                        existing.as_ref() == Some(&types)
                    })
                });
                let function = Arc::new(function);
                if let Some(slot) = replaced.and_then(|position| overloads.get_mut(position)) {
                    *slot = function;
                } else {
                    overloads.push(function);
                }
                Entry::defined(overloads)
            }
            Lookup::Missing => Entry::defined(vec![Arc::new(function)]),
            Lookup::Unknown => Entry::Unknown,
        };
        self.functions.insert(key, entry);
    }

    /// Whether at most one schema can hold the functions that `name` refers to.
    fn is_only_schema_with_function(&self, name: QualifiedName, search_path: &[String]) -> bool {
        name.schema.is_some()
            || super::function_search_path(search_path)
                .filter(|schema| !self.functions_in(schema, name.name).is_missing())
                .nth(1)
                .is_none()
    }

    /// Removes the overload of `object` from its function set and returns it, if it can be
    /// identified. If it can't, the function set becomes unknown. If no overload has the
    /// signature, Postgres rejects or skips the statement, and the function set stays.
    pub(super) fn take_function(
        &mut self,
        object: &protobuf::ObjectWithArgs,
        search_path: &[String],
    ) -> Lookup<Arc<FunctionInfo>> {
        let Some(name) = QualifiedName::of(&object.objname) else {
            return Lookup::Unknown;
        };
        let Some(key) = self.function_key(name.schema, name.name, search_path) else {
            return Lookup::Unknown;
        };
        let Lookup::Found(mut overloads) = self.functions_in(&key.0, &key.1) else {
            return Lookup::Unknown;
        };

        let arg_count = object.objargs.len();
        let argument_types = (!object.args_unspecified)
            .then(|| {
                object
                    .objargs
                    .iter()
                    .map(|arg| {
                        let name = match arg.node.as_ref()? {
                            pgls_query::NodeEnum::TypeName(name) => name,
                            _ => return None,
                        };
                        crate::typing::normalize_type_name(self, name, search_path).0
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
        let typed_position = argument_types.as_ref().and_then(|arguments| {
            let mut candidates = overloads.iter().enumerate().filter(|(_, overload)| {
                overload
                    .signature
                    .as_ref()
                    .and_then(FunctionSignature::input_types)
                    .is_some_and(|types| types.iter().copied().eq(arguments.iter()))
            });
            match (candidates.next(), candidates.next()) {
                (Some((position, _)), None) => Some(position),
                _ => None,
            }
        });
        if let Some(arguments) = &argument_types
            && self.is_only_schema_with_function(name, search_path)
            && overloads.iter().all(|overload| {
                // The arguments that name a procedure or an aggregate can differ from its input
                // types, e.g. include the output arguments of a procedure.
                matches!(overload.kind, FunctionKind::Function | FunctionKind::Window)
                    && overload
                        .signature
                        .as_ref()
                        .and_then(FunctionSignature::input_types)
                        .is_some_and(|types| !types.iter().copied().eq(arguments.iter()))
            })
        {
            return Lookup::Missing;
        }
        let position = if object.args_unspecified || overloads.len() == 1 {
            (overloads.len() == 1).then_some(0)
        } else if let Some(position) = typed_position {
            Some(position)
        } else {
            // Unknown argument types retain the old arity fallback. A known but unmatched
            // signature must not select a different overload merely because its arity agrees.
            if argument_types.is_some()
                || overloads.iter().any(|overload| overload.max_args.is_none())
            {
                None
            } else {
                let mut candidates = overloads
                    .iter()
                    .enumerate()
                    .filter(|(_, overload)| overload.max_args == Some(arg_count));
                match (candidates.next(), candidates.next()) {
                    (Some((position, _)), None) => Some(position),
                    _ => None,
                }
            }
        };

        let Some(position) = position else {
            self.functions.insert(key, Entry::Unknown);
            return Lookup::Unknown;
        };
        let function = overloads.remove(position);
        let entry = if overloads.is_empty() {
            Entry::Dropped
        } else {
            Entry::defined(overloads)
        };
        self.functions.insert(key, entry);
        Lookup::Found(function)
    }

    /// Moves a function to a new schema or name. If the function can't be identified, the
    /// target becomes unknown.
    pub(super) fn move_function(
        &mut self,
        object: &protobuf::ObjectWithArgs,
        new_schema: Option<&str>,
        new_name: Option<&str>,
        search_path: &[String],
    ) {
        let function = self.take_function(object, search_path);
        match function {
            Lookup::Missing => {}
            Lookup::Found(function) => {
                let mut function = Arc::unwrap_or_clone(function);
                if let Some(schema) = new_schema {
                    function.schema = schema.to_owned();
                }
                if let Some(name) = new_name {
                    function.name = name.to_owned();
                }
                function.origin = Origin::File;
                self.add_function(function);
            }
            Lookup::Unknown => {
                let Some(name) = QualifiedName::of(&object.objname) else {
                    return;
                };
                let schema = new_schema
                    .or(name.schema)
                    .map_or_else(|| self.creation_schema(None, search_path), str::to_owned);
                let name = new_name.unwrap_or(name.name).to_owned();
                self.functions.insert((schema, name), Entry::Unknown);
            }
        }
    }
}

pub(super) fn column_info(
    catalog: &Catalog,
    column: &protobuf::ColumnDef,
    search_path: &[String],
) -> ColumnInfo {
    // Postgres checks for the serial pseudo-types before it looks the name up, and turns them
    // into integer columns. They aren't types, so a lookup wouldn't find them.
    let (type_label, type_id) = match column.type_name.as_ref() {
        Some(name) => match crate::serial_type(name) {
            Some(serial) => {
                let integer_type = serial.integer_type();
                (
                    Some(integer_type.to_owned()),
                    catalog.builtin_type(integer_type),
                )
            }
            None => (
                QualifiedName::of_type_name(name).map(|name| name.name.to_owned()),
                crate::typing::normalize_type_name(catalog, name, search_path).0,
            ),
        },
        None => (None, None),
    };
    let (generated, identity) = column_kinds(column);
    ColumnInfo {
        generated,
        identity,
        ..ColumnInfo::new(
            column.colname.clone(),
            type_label,
            type_id.map(crate::typing::Type::Named),
        )
    }
}

/// Whether a column definition has a `GENERATED ALWAYS AS (...)` clause and whether it has a
/// `GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY` clause, like [`transformColumnDefinition`].
///
/// [`transformColumnDefinition`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_utilcmd.c#L591
fn column_kinds(column: &protobuf::ColumnDef) -> (Generated, Identity) {
    let mut kinds = (Generated::No, Identity::No);
    for constraint in &column.constraints {
        let Some(NodeEnum::Constraint(constraint)) = &constraint.node else {
            continue;
        };
        match constraint.contype() {
            protobuf::ConstrType::ConstrGenerated => {
                kinds.0 = Generated::from_code(&constraint.generated_kind);
            }
            protobuf::ConstrType::ConstrIdentity => {
                kinds.1 = Identity::from_code(&constraint.generated_when);
            }
            _ => {}
        }
    }
    kinds
}

pub(super) fn function_info(
    schema: &str,
    name: &str,
    kind: FunctionKind,
    min_args: usize,
    max_args: Option<usize>,
) -> FunctionInfo {
    FunctionInfo {
        schema: schema.to_owned(),
        name: name.to_owned(),
        kind,
        min_args,
        max_args,
        returns_set: false,
        return_columns: None,
        volatility: None,
        origin: Origin::File,
        id: None,
        signature: None,
    }
}

/// Applies explicit column names (`CREATE VIEW v (a, b)`, `CREATE TABLE t (a, b) AS`). Columns
/// without an explicit name keep their derived name.
pub(super) fn rename_columns(
    columns: Option<Vec<ColumnInfo>>,
    names: &[Node],
) -> Option<Vec<ColumnInfo>> {
    rename(columns, names, |column, name| column.name = name)
}

/// Renames the first columns, like [`buildRelationAliases`]. The columns are unknown if there
/// are more names than columns, which Postgres rejects.
///
/// [`buildRelationAliases`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L1224
pub fn rename<T>(
    columns: Option<Vec<T>>,
    names: &[Node],
    set_name: impl Fn(&mut T, String),
) -> Option<Vec<T>> {
    if names.is_empty() {
        return columns;
    }
    let mut columns = columns?;
    let names = Node::string_values(names)?;
    if names.len() > columns.len() {
        return None;
    }
    for (column, name) in columns.iter_mut().zip(names) {
        set_name(column, name);
    }
    Some(columns)
}
