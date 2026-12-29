//! The catalog as a [`Snapshot`], for features that list database objects, like completions
//! and hover.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::journal::JournaledSet;
use super::{Catalog, Entry, Key, KeyRef, key};
use crate::lookup::{
    ColumnInfo, FunctionInfo, FunctionKind, IndexInfo, Origin, RelationInfo, RelationKind, TypeInfo,
};
use crate::snapshot::{
    ArgumentMode, Column, ColumnClassKind, Function, Index, PostgresType, PostgresTypeAttribute,
    ProcKind, Schema, Sequence, Snapshot, Table, TableKind, TypeAttributes,
};
use crate::typing::{Type, TypeId};

impl Catalog {
    /// The database snapshot with the changes of the file applied.
    ///
    /// Objects created by the file only carry what the file says about them: names, kinds,
    /// column types, and the arguments and results of functions. Objects the catalog can't
    /// follow keep their database definition. `None` without a database snapshot.
    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        let base = self.base.as_ref()?;
        if self.schemas.is_empty()
            && self.relations.is_empty()
            && self.types.is_empty()
            && self.functions.is_empty()
            && self.indexes.is_empty()
        {
            return Some(Arc::clone(base.snapshot()));
        }

        let mut builder = Builder {
            snapshot: Snapshot::clone(base.snapshot()),
            next_id: -1,
            type_ids: FxHashMap::default(),
            tables: FxHashMap::default(),
            types: FxHashMap::default(),
            type_names: FxHashMap::default(),
            sequences: FxHashSet::default(),
        };

        builder.apply_schemas(self);
        builder.drop_replaced(&self.dropped_types);
        builder.update_database_functions(&self.functions);
        for (name, exists) in &self.schemas {
            if *exists {
                builder.create_schema(name);
            }
        }
        builder.index();
        for entry in self.types.values() {
            if let Entry::Defined(type_) = entry
                && type_.origin == Origin::File
            {
                builder.allocate_type(type_);
            }
        }
        // The relations have different names, so dropping them all after defining the others
        // removes the same objects as dropping them in between.
        let mut defined = Vec::new();
        for entry in self.relations.values() {
            if let Entry::Defined(relation) = entry
                && let Some((table_id, class_kind)) = builder.define_relation(relation)
            {
                defined.push((table_id, class_kind, relation.as_ref()));
            }
        }
        builder.drop_relations(&dropped(&self.relations));
        builder.define_columns(&defined);

        let dropped_types = dropped(&self.types);
        if !dropped_types.is_empty() {
            builder.snapshot.types.retain(|type_| {
                !dropped_types.contains(&(type_.schema.as_str(), type_.name.as_str()))
            });
        }
        builder.index();
        builder.update_database_types(self);
        for (key, entry) in self.types.iter() {
            if let Entry::Defined(type_) = entry
                && type_.origin == Origin::File
            {
                builder.define_type(key, type_);
            }
        }
        builder.add_file_functions(self);

        let mut replaced_indexes = FxHashSet::default();
        let mut defined_indexes = Vec::new();
        for ((schema, name), entry) in &self.indexes {
            match entry {
                Entry::Defined(index) if index.origin == Origin::File => {
                    replaced_indexes.insert((schema.as_str(), name.as_str()));
                    defined_indexes.push(index.as_ref());
                }
                Entry::Dropped => {
                    replaced_indexes.insert((schema.as_str(), name.as_str()));
                }
                _ => {}
            }
        }
        builder.define_indexes(&replaced_indexes, &defined_indexes);

        Some(Arc::new(builder.snapshot))
    }
}

/// The schemas and names of the objects that the file drops.
fn dropped<T>(entries: &FxHashMap<Key, Entry<T>>) -> FxHashSet<(&str, &str)> {
    entries
        .iter()
        .filter(|(_, entry)| matches!(entry, Entry::Dropped))
        .map(|((schema, name), _)| (schema.as_str(), name.as_str()))
        .collect()
}

struct Builder {
    snapshot: Snapshot,
    /// Ids of objects created by the file are negative, so they never collide with oids.
    next_id: i64,
    type_ids: FxHashMap<TypeId, i64>,
    /// The ids of the tables and types of `snapshot` by schema and name, and of the types by
    /// name, see [`Self::index`]. Each keeps the first object of a name in `snapshot`.
    tables: FxHashMap<Key, i64>,
    types: FxHashMap<Key, i64>,
    type_names: FxHashMap<String, i64>,
    sequences: FxHashSet<Key>,
}

impl Builder {
    /// Indexes the tables, types and sequences of the snapshot, so that finding one by name
    /// doesn't search all of them.
    fn index(&mut self) {
        let snapshot = &self.snapshot;
        self.tables.clear();
        for table in &snapshot.tables {
            self.tables
                .entry(key(&table.schema, &table.name))
                .or_insert(table.id);
        }
        self.types.clear();
        self.type_names.clear();
        for type_ in &snapshot.types {
            index_type(&mut self.types, &mut self.type_names, type_);
        }
        self.sequences = snapshot
            .sequences
            .iter()
            .map(|sequence| key(&sequence.schema, &sequence.name))
            .collect();
    }

    fn push_type(&mut self, type_: PostgresType) {
        index_type(&mut self.types, &mut self.type_names, &type_);
        self.snapshot.types.push(type_);
    }

    fn next_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id -= 1;
        id
    }

    /// Gives the database objects the names their schemas have in the file, and removes those of
    /// the schemas it dropped. A database function the file still has stays, wherever it is:
    /// [`Self::update_database_functions`] moves it to its schema in the file.
    fn apply_schemas(&mut self, catalog: &Catalog) {
        if catalog.dropped_schemas.is_empty() && catalog.renamed_schemas.is_empty() {
            return;
        }
        let kept: FxHashSet<i64> = catalog
            .functions
            .values()
            .filter_map(|entry| match entry {
                Entry::Defined(overloads) => Some(overloads.iter().filter_map(|f| f.id)),
                _ => None,
            })
            .flatten()
            .collect();
        // Whether an object in `schema` stays, after renaming its schema.
        let stays = |schema: &mut String| match catalog.file_schema(schema) {
            Some(name) => {
                if name != schema {
                    *schema = name.to_owned();
                }
                true
            }
            None => false,
        };
        let snapshot = &mut self.snapshot;
        snapshot
            .schemas
            .retain_mut(|schema| stays(&mut schema.name));
        snapshot.tables.retain_mut(|table| stays(&mut table.schema));
        snapshot
            .columns
            .retain_mut(|column| stays(&mut column.schema_name));
        snapshot
            .functions
            .retain_mut(|function| kept.contains(&function.id) || stays(&mut function.schema));
        snapshot.types.retain_mut(|type_| stays(&mut type_.schema));
        snapshot
            .operators
            .retain_mut(|operator| stays(&mut operator.schema));
        snapshot
            .sequences
            .retain_mut(|sequence| stays(&mut sequence.schema));
        snapshot
            .indexes
            .retain_mut(|index| stays(&mut index.schema));
        snapshot
            .policies
            .retain_mut(|policy| stays(&mut policy.schema_name));
        snapshot
            .triggers
            .retain_mut(|trigger| stays(&mut trigger.table_schema));
    }

    fn create_schema(&mut self, name: &str) {
        if self
            .snapshot
            .schemas
            .iter()
            .any(|schema| schema.name == name)
        {
            return;
        }
        let id = self.next_id();
        self.snapshot.schemas.push(Schema {
            id,
            name: name.to_owned(),
            ..Default::default()
        });
    }

    /// Removes the database's tables and types with these names, with all that belongs to them. The
    /// file may define others with the names, which don't have their properties.
    fn drop_replaced(&mut self, dropped: &JournaledSet<Key>) {
        if dropped.is_empty() {
            return;
        }
        let tables: FxHashSet<Key> = self
            .snapshot
            .tables
            .iter()
            .map(|table| key(&table.schema, &table.name))
            .filter(|table| dropped.contains(table))
            .collect();
        // Not `dropped` itself: a sequence may have the name of a type that isn't a table's.
        self.drop_relations(
            &tables
                .iter()
                .map(|(schema, name)| (schema.as_str(), name.as_str()))
                .collect(),
        );
        self.snapshot.types.retain(|type_| {
            !dropped.contains(&(type_.schema.as_str(), type_.name.as_str()) as &dyn KeyRef)
        });
    }

    fn drop_relations(&mut self, dropped: &FxHashSet<(&str, &str)>) {
        if dropped.is_empty() {
            return;
        }
        let snapshot = &mut self.snapshot;
        let is_dropped = |schema: &str, name: &str| dropped.contains(&(schema, name));
        snapshot
            .tables
            .retain(|table| !is_dropped(&table.schema, &table.name));
        snapshot
            .columns
            .retain(|column| !is_dropped(&column.schema_name, &column.table_name));
        snapshot
            .sequences
            .retain(|sequence| !is_dropped(&sequence.schema, &sequence.name));
        snapshot
            .indexes
            .retain(|index| !is_dropped(&index.schema, &index.table_name));
        snapshot
            .policies
            .retain(|policy| !is_dropped(&policy.schema_name, &policy.table_name));
        snapshot
            .triggers
            .retain(|trigger| !is_dropped(&trigger.table_schema, &trigger.table_name));
    }

    /// Replaces the indexes of `replaced`, the schemas and names of the indexes that the file
    /// defines or drops, with those it `defines`.
    fn define_indexes(&mut self, replaced: &FxHashSet<(&str, &str)>, defines: &[&IndexInfo]) {
        if !replaced.is_empty() {
            self.snapshot
                .indexes
                .retain(|index| !replaced.contains(&(index.schema.as_str(), index.name.as_str())));
        }
        for index in defines {
            let id = self.next_id();
            self.snapshot.indexes.push(Index {
                id,
                schema: index.schema.clone(),
                name: index.name.clone(),
                table_name: index.table.clone(),
                columns: index.columns.clone(),
            });
        }
    }

    /// Adds the table of a relation, or finds the one of the database. Returns its id and the
    /// class of its columns when the columns are known, for [`Self::define_columns`].
    fn define_relation(&mut self, relation: &RelationInfo) -> Option<(i64, ColumnClassKind)> {
        let (table_kind, class_kind) = match relation.kind {
            RelationKind::Table => (TableKind::Ordinary, ColumnClassKind::OrdinaryTable),
            RelationKind::PartitionedTable => {
                (TableKind::Partitioned, ColumnClassKind::PartitionedTable)
            }
            RelationKind::View => (TableKind::View, ColumnClassKind::View),
            RelationKind::MaterializedView => (
                TableKind::MaterializedView,
                ColumnClassKind::MaterializedView,
            ),
            RelationKind::ForeignTable => (TableKind::Ordinary, ColumnClassKind::ForeignTable),
            RelationKind::Other => {
                self.define_sequence(relation);
                return None;
            }
        };

        let key = key(&relation.schema, &relation.name);
        let table_id = match self.tables.get(&key) {
            Some(id) => *id,
            None => {
                let id = self.next_id();
                self.snapshot.tables.push(Table {
                    id,
                    schema: relation.schema.clone(),
                    name: relation.name.clone(),
                    table_kind,
                    ..Default::default()
                });
                self.tables.insert(key, id);
                id
            }
        };

        // Without known columns, a database table keeps its columns.
        relation.columns.is_some().then_some((table_id, class_kind))
    }

    /// Replaces the columns of the tables of `defined`, in its order, keeping the database
    /// definition of the columns that keep their type.
    fn define_columns(&mut self, defined: &[(i64, ColumnClassKind, &RelationInfo)]) {
        let table_ids: FxHashSet<i64> = defined.iter().map(|(id, _, _)| *id).collect();
        let mut previous: FxHashMap<i64, FxHashMap<String, Column>> = FxHashMap::default();
        self.snapshot.columns.retain(|column| {
            if table_ids.contains(&column.table_oid) {
                previous
                    .entry(column.table_oid)
                    .or_default()
                    .insert(column.name.clone(), column.clone());
                false
            } else {
                true
            }
        });

        for (table_id, class_kind, relation) in defined {
            let table_id = *table_id;
            let mut previous = previous.remove(&table_id).unwrap_or_default();
            for (number, column) in relation.columns.iter().flatten().enumerate() {
                let column = match previous.remove(&column.name) {
                    Some(mut previous) if previous.type_name == column.type_name => {
                        previous.number = number as i64 + 1;
                        // `DROP EXPRESSION` makes a generated column ordinary, without a default.
                        if previous.generated.is_generated() && !column.generated.is_generated() {
                            previous.default_expr = None;
                        }
                        previous.generated = column.generated;
                        previous.identity = column.identity;
                        previous
                    }
                    _ => Column {
                        name: column.name.clone(),
                        table_name: relation.name.clone(),
                        table_oid: table_id,
                        class_kind: *class_kind,
                        number: number as i64 + 1,
                        schema_name: relation.schema.clone(),
                        type_id: column
                            .ty
                            .as_ref()
                            .and_then(|ty| match ty {
                                Type::Named(id) => self.id_for(id),
                                _ => None,
                            })
                            .unwrap_or_else(|| self.type_id(column.type_name.as_deref())),

                        type_name: column.type_name.clone(),
                        is_nullable: true,
                        is_primary_key: false,
                        is_unique: false,
                        default_expr: None,
                        generated: column.generated,
                        identity: column.identity,
                        varchar_length: None,
                        comment: None,
                    },
                };
                self.snapshot.columns.push(column);
            }
        }
    }

    fn define_sequence(&mut self, relation: &RelationInfo) {
        let key = key(&relation.schema, &relation.name);
        if !self.sequences.contains(&key) {
            self.sequences.insert(key);
            let id = self.next_id();
            self.snapshot.sequences.push(Sequence {
                id,
                schema: relation.schema.clone(),
                name: relation.name.clone(),
            });
        }
    }

    fn allocate_type(&mut self, info: &TypeInfo) {
        let Some(TypeId::File(file_id)) = &info.id else {
            return;
        };
        if self.types.contains_key(&key(&info.schema, &info.name)) {
            return;
        }
        let id = self.next_id();
        self.type_ids.insert(TypeId::File(*file_id), id);
    }

    /// Gives the composite types of the database that the file altered, and the row types of its
    /// tables, their attributes in the file.
    fn update_database_types(&mut self, catalog: &Catalog) {
        let mut types = std::mem::take(&mut self.snapshot.types);
        for type_ in &mut types {
            let name = (type_.schema.as_str(), type_.name.as_str());
            if let Some(Entry::Defined(info)) = catalog.types.get(&name as &dyn KeyRef)
                && info.origin == Origin::File
                && let Some(attributes) = &info.attributes
            {
                type_.attributes = self.type_attributes(attributes);
            }
        }
        self.snapshot.types = types;
    }

    fn type_attributes(&self, attributes: &[ColumnInfo]) -> TypeAttributes {
        let attrs = attributes
            .iter()
            .map(|attribute| PostgresTypeAttribute {
                name: attribute.name.clone(),
                type_id: attribute
                    .ty
                    .as_ref()
                    .and_then(|ty| match ty {
                        Type::Named(id) => self.id_for(id),
                        _ => None,
                    })
                    .unwrap_or_else(|| self.type_id(attribute.type_name.as_deref())),
            })
            .collect();
        TypeAttributes { attrs }
    }

    fn define_type(&mut self, (schema, name): &Key, info: &TypeInfo) {
        if self.types.contains_key(&key(schema, name)) {
            return;
        }
        let Some(id) = info.id.as_ref().and_then(|id| self.id_for(id)) else {
            return;
        };
        let attributes = self.type_attributes(info.attributes.as_deref().unwrap_or_default());
        let mut type_ = PostgresType {
            id,
            name: name.clone(),
            schema: schema.clone(),
            attributes,
            ..Default::default()
        };
        type_.typtype = info.kind.into();
        type_.typcategory = info.category.map(|c| c.to_string()).unwrap_or_default();
        type_.typispreferred = info.preferred.unwrap_or(false);
        type_.typelem = info
            .element
            .as_ref()
            .and_then(|id| self.id_for(id))
            .unwrap_or(0);
        type_.typarray = info
            .array
            .as_ref()
            .and_then(|id| self.id_for(id))
            .unwrap_or(0);
        type_.typbasetype = info
            .base
            .as_ref()
            .and_then(|id| self.id_for(id))
            .unwrap_or(0);
        type_.typrelid = info
            .relation
            .unwrap_or_else(|| self.tables.get(&key(schema, name)).copied().unwrap_or(0));
        type_.is_array = info.element.is_some();
        self.push_type(type_);
    }

    /// Applies the changes of the file to the database functions. A database function the file
    /// altered, renamed or moved keeps its database definition, with the schema, name and
    /// volatility the file gave it. One that the file dropped or replaced is no longer in its
    /// function set and is removed.
    fn update_database_functions(
        &mut self,
        functions: &FxHashMap<Key, Entry<Vec<Arc<FunctionInfo>>>>,
    ) {
        let mut database_functions: FxHashMap<i64, &FunctionInfo> = FxHashMap::default();
        let mut changed_sets: FxHashSet<(&str, &str)> = FxHashSet::default();
        for ((schema, name), entry) in functions {
            match entry {
                Entry::Defined(overloads) => {
                    database_functions.extend(
                        overloads
                            .iter()
                            .filter_map(|function| Some((function.id?, &**function))),
                    );
                    changed_sets.insert((schema, name));
                }
                Entry::Dropped => {
                    changed_sets.insert((schema, name));
                }
                // The functions of a set we can't follow keep their database definition.
                Entry::Unknown => {}
            }
        }
        self.snapshot.functions.retain_mut(|function| {
            let Some(info) = database_functions.get(&function.id) else {
                return !changed_sets.contains(&(function.schema.as_str(), function.name.as_str()));
            };
            function.schema.clone_from(&info.schema);
            function.name.clone_from(&info.name);
            if let Some(volatility) = info.volatility {
                function.behavior = volatility;
            }
            true
        });
    }

    /// Adds the functions the file created to the snapshot of `catalog`.
    fn add_file_functions(&mut self, catalog: &Catalog) {
        for (key, entry) in catalog.functions.iter() {
            if let Entry::Defined(overloads) = entry {
                for function in overloads.iter().filter(|function| function.id.is_none()) {
                    self.add_function(catalog, key, function);
                }
            }
        }
    }

    fn add_function(&mut self, catalog: &Catalog, (schema, name): &Key, info: &FunctionInfo) {
        let signature = info.signature.as_ref();
        let procedure = info.kind == FunctionKind::Procedure;
        let argument_types =
            signature.and_then(|signature| signature.arguments_text(catalog, procedure));
        let args = signature
            .map(|signature| {
                signature
                    .arguments
                    .iter()
                    .map(|argument| crate::snapshot::FunctionArg {
                        mode: ArgumentMode::from(argument.mode).into(),
                        name: argument.name.clone().unwrap_or_default(),
                        type_id: argument
                            .ty
                            .as_ref()
                            .and_then(|id| self.id_for(id))
                            .unwrap_or(0),
                        has_default: Some(false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let id = self.next_id();
        self.snapshot.functions.push(Function {
            id,
            schema: schema.clone(),
            name: name.clone(),
            kind: match info.kind {
                FunctionKind::Function => ProcKind::Function,
                FunctionKind::Aggregate => ProcKind::Aggregate,
                FunctionKind::Window => ProcKind::Window,
                FunctionKind::Procedure => ProcKind::Procedure,
            },
            is_set_returning_function: signature.map_or(info.returns_set, |s| s.returns_set),
            input_defaults: signature.map_or(0, |s| s.input_defaults as i16),
            variadic_type_id: signature
                .and_then(|s| s.variadic_element.as_ref())
                .and_then(|id| self.id_for(id))
                .unwrap_or(0),
            return_type_id: signature
                .and_then(|s| s.return_type.as_ref())
                .and_then(|id| self.id_for(id)),
            args: crate::snapshot::FunctionArgs { args },
            argument_types,
            return_type: signature.and_then(|signature| signature.result_text(catalog, procedure)),
            behavior: info.volatility.unwrap_or_default(),
            ..Default::default()
        });
    }

    fn id_for(&self, id: &TypeId) -> Option<i64> {
        match id {
            TypeId::Snapshot(id) => Some(*id),
            TypeId::File(_) => self.type_ids.get(id).copied(),
        }
    }

    /// The oid of a type, given its name as the catalog writes it (`int4`, `public.my_enum`).
    /// `0` if unknown.
    fn type_id(&self, type_name: Option<&str>) -> i64 {
        let Some(type_name) = type_name else {
            return 0;
        };
        let (schema, name) = match type_name.rsplit_once('.') {
            Some((schema, name)) => (Some(schema), name),
            None => (None, type_name),
        };
        // An unqualified name is the type in `pg_catalog`, or else the first of that name.
        let found = match schema {
            Some(schema) => self.types.get(&key(schema, name)),
            None => self
                .types
                .get(&key("pg_catalog", name))
                .or_else(|| self.type_names.get(name)),
        };
        found.copied().unwrap_or(0)
    }
}

/// Adds a type to the indexes of [`Builder`], unless they have one of its name already.
fn index_type(
    types: &mut FxHashMap<Key, i64>,
    type_names: &mut FxHashMap<String, i64>,
    type_: &PostgresType,
) {
    types
        .entry(key(&type_.schema, &type_.name))
        .or_insert(type_.id);
    type_names.entry(type_.name.clone()).or_insert(type_.id);
}
