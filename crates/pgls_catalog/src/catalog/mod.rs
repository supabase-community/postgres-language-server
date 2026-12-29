//! The database snapshot plus the changes made by the statements of the current file.
//!
//! [`CatalogBase`] indexes the database snapshot once. [`Catalog`] layers the effects of the
//! file's DDL on top of it without touching the database, and [`Catalog::snapshot`] turns the
//! result back into a snapshot. Everything the catalog can't be sure about
//! is reported as [`Lookup::Unknown`], so rules built on it never report false positives.

mod base;
mod ddl;
#[cfg(debug_assertions)]
mod debug_state;
mod derive;
mod journal;
mod materialize;
mod overlay;
#[cfg(test)]
mod tests;
mod types;

use crate::Snapshot;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use pgls_query::QualifiedName;
use pgls_query::protobuf::CallStmt;

use crate::Candidates;
use crate::lookup::{
    ClassKind, ColumnInfo, FunctionInfo, FunctionKind, IndexInfo, Lookup, RelationInfo,
    RelationKind, TypeInfo, TypeKind,
};
use crate::typing::{Polymorphic, TypeId};
use crate::{CastInfo, OperatorInfo, OperatorKind};

pub use base::CatalogBase;
#[cfg(debug_assertions)]
pub use debug_state::renumber_file_types;
use journal::{Journal, JournaledChildren, JournaledMap, JournaledSet};
pub use overlay::rename;
use types::FileTypes;

/// `(schema, name)` of a catalog object.
type Key = (String, String);

/// The state of an object that the file changed. Objects are shared between clones of the
/// catalog, like the checkpoints of the editor walk, and with the undo log of a transaction.
/// They are copied when one of them changes.
#[derive(Debug, Clone)]
enum Entry<T> {
    /// Created or altered by the file.
    Defined(Arc<T>),
    /// Dropped (or renamed away) by the file.
    Dropped,
    /// Changed by the file in a way the catalog can't follow.
    Unknown,
}

impl<T> Entry<T> {
    fn defined(value: T) -> Self {
        Self::Defined(Arc::new(value))
    }
}

impl<T: Clone> Entry<T> {
    /// Changes the object, if the file defined it. Copies it if a clone of the catalog shares it.
    fn change(&mut self, change: impl FnOnce(&mut T)) {
        if let Self::Defined(value) = self {
            change(Arc::make_mut(value));
        }
    }
}

/// The catalog as seen by a statement: the database snapshot plus the changes made by the
/// statements before it.
#[derive(Clone)]
pub struct Catalog {
    base: Option<Arc<CatalogBase>>,
    /// Schemas created (`true`) or dropped (`false`) by the file.
    schemas: JournaledMap<String, bool>,
    /// Schemas dropped or renamed at some point of the file. The database objects in them are gone
    /// from that name, even if the schema was created again afterwards.
    dropped_schemas: JournaledSet<String>,
    /// Schemas renamed by the file: the database schema whose objects each new name holds. The
    /// lookups of database objects go through it, so a rename doesn't copy them.
    renamed_schemas: JournaledMap<String, String>,
    relations: JournaledMap<Key, Entry<RelationInfo>>,
    types: FileTypes,
    /// The names of the tables and types that the file dropped, renamed or moved, also if it
    /// created another object with the name since: the database's object of the name is gone.
    dropped_types: JournaledSet<Key>,
    /// All overloads with a given name.
    functions: JournaledMap<Key, Entry<Vec<Arc<FunctionInfo>>>>,
    /// The operators with a schema and name that the file changed: those of the database it kept,
    /// then those it created. The database's operators of the other names stay in the snapshot.
    operators: JournaledMap<Key, Entry<Vec<OperatorInfo>>>,
    /// Inheritance children and partitions created or attached by the file, by parent.
    children: JournaledChildren,
    /// Inheritance children of [`Catalog::children`] whose inherited columns may also be their own,
    /// or inherited from another parent. They keep a column their parent drops.
    children_with_own_columns: JournaledSet<Key>,
    /// The views that the file created, by the relations their queries name, and the typed tables
    /// (`CREATE TABLE ... OF type`), by their composite type. The database's aren't known.
    dependents: JournaledChildren,
    indexes: JournaledMap<Key, Entry<IndexInfo>>,
    /// Set once the file may have created an index whose name we don't know: one with a
    /// generated name, or one that comes with a constraint or a partition. From then on, no
    /// index is known to be missing.
    indexes_incomplete: bool,
    /// Set once the file changed the columns of a database table. Its partitions and
    /// inheritance children in the database changed too, but we don't know which they are.
    database_columns_changed: bool,
    /// Set once the file dropped a database table with its partitions or inheritance children.
    /// We don't know which those of the database are, so the columns of all are unknown.
    database_children_dropped: bool,
    /// Set once the file dropped a database relation with `CASCADE`. We don't know which views of
    /// the database use it, so the columns of all are unknown.
    database_views_dropped: bool,
    /// Set once the file ran a statement with effects the catalog can't model (`DO`, `CALL`,
    /// `CREATE EXTENSION` of a new extension, ...). From then on, nothing is known to be missing.
    tainted: bool,
    /// Whether the last statement was a no-op because of `IF NOT EXISTS`: the object it would
    /// create is known to exist. See [`Catalog::skipped_existing`].
    skipped_existing: bool,
    /// Whether lookups ignore [`Catalog::tainted`], for editor features. See
    /// [`Catalog::best_effort`].
    best_effort: bool,
    casts_incomplete: bool,
    operators_incomplete: bool,
    /// The open transaction and its savepoints, outermost first. While there is one, the maps
    /// record an undo log, and `ROLLBACK` undoes their writes back to the savepoint.
    savepoints: Vec<Savepoint>,
    /// Shared across clones of the catalog so rolled-back type identities are never reused.
    next_file_type_id: Arc<AtomicU64>,
}

/// How many maps [`Catalog::journals`] returns.
const JOURNALS: usize = 13;

/// `BEGIN` (`name: None`) or `SAVEPOINT`: the length of each map's undo log and the flags at
/// that point.
#[derive(Debug, Clone)]
struct Savepoint {
    name: Option<String>,
    undo_lens: [usize; JOURNALS],
    flags: Flags,
}

/// The flags of [`Catalog`] that `ROLLBACK` restores.
#[derive(Debug, Clone, Copy)]
struct Flags {
    indexes_incomplete: bool,
    database_columns_changed: bool,
    database_children_dropped: bool,
    database_views_dropped: bool,
    tainted: bool,
    skipped_existing: bool,
    casts_incomplete: bool,
    operators_incomplete: bool,
}

impl Catalog {
    /// The catalog of a database snapshot, before the file changed it.
    pub fn from_snapshot(snapshot: impl Into<Arc<Snapshot>>) -> Self {
        Self::from_base(Arc::new(CatalogBase::new(snapshot.into())))
    }

    /// The catalog of an indexed snapshot, which files share.
    pub fn from_base(base: Arc<CatalogBase>) -> Self {
        Self::new(Some(base))
    }

    /// A catalog without a database: every lookup of an object the file didn't create is
    /// [`Lookup::Unknown`].
    pub fn without_database() -> Self {
        Self::new(None)
    }

    fn new(base: Option<Arc<CatalogBase>>) -> Self {
        Self {
            base,
            schemas: JournaledMap::default(),
            dropped_schemas: JournaledSet::default(),
            renamed_schemas: JournaledMap::default(),
            relations: JournaledMap::default(),
            types: FileTypes::default(),
            dropped_types: JournaledSet::default(),
            functions: JournaledMap::default(),
            operators: JournaledMap::default(),
            children: JournaledChildren::default(),
            children_with_own_columns: JournaledSet::default(),
            dependents: JournaledChildren::default(),
            indexes: JournaledMap::default(),
            indexes_incomplete: false,
            database_columns_changed: false,
            database_children_dropped: false,
            database_views_dropped: false,
            tainted: false,
            skipped_existing: false,
            best_effort: false,
            casts_incomplete: false,
            operators_incomplete: false,
            savepoints: Vec::new(),
            next_file_type_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// The maps of the overlay, whose writes a transaction can undo.
    fn journals(&mut self) -> [&mut dyn Journal; JOURNALS] {
        let [types, type_keys] = self.types.journals();
        [
            &mut self.schemas,
            &mut self.dropped_schemas,
            &mut self.renamed_schemas,
            &mut self.relations,
            types,
            type_keys,
            &mut self.dropped_types,
            &mut self.functions,
            &mut self.operators,
            &mut self.children,
            &mut self.children_with_own_columns,
            &mut self.dependents,
            &mut self.indexes,
        ]
    }

    fn flags(&self) -> Flags {
        Flags {
            indexes_incomplete: self.indexes_incomplete,
            database_columns_changed: self.database_columns_changed,
            database_children_dropped: self.database_children_dropped,
            database_views_dropped: self.database_views_dropped,
            tainted: self.tainted,
            skipped_existing: self.skipped_existing,
            casts_incomplete: self.casts_incomplete,
            operators_incomplete: self.operators_incomplete,
        }
    }

    fn restore_flags(&mut self, flags: Flags) {
        let Flags {
            indexes_incomplete,
            database_columns_changed,
            database_children_dropped,
            database_views_dropped,
            tainted,
            skipped_existing,
            casts_incomplete,
            operators_incomplete,
        } = flags;
        self.indexes_incomplete = indexes_incomplete;
        self.database_columns_changed = database_columns_changed;
        self.database_children_dropped = database_children_dropped;
        self.database_views_dropped = database_views_dropped;
        self.tainted = tainted;
        self.skipped_existing = skipped_existing;
        self.casts_incomplete = casts_incomplete;
        self.operators_incomplete = operators_incomplete;
    }

    /// Whether the catalog starts from a database snapshot. Without one, every lookup is
    /// [`Lookup::Unknown`].
    pub fn has_base(&self) -> bool {
        self.base.is_some()
    }

    pub(super) fn allocate_type_id(&self) -> TypeId {
        TypeId::File(self.next_file_type_id.fetch_add(1, Ordering::Relaxed))
    }

    /// The triggers of the database snapshot that execute a function named `function`, in any
    /// schema. The triggers that the file creates or drops aren't followed.
    pub fn snapshot_triggers_of<'s>(
        &'s self,
        function: &'s str,
    ) -> impl Iterator<Item = &'s crate::Trigger> + 's {
        self.base
            .iter()
            .flat_map(|base| &base.snapshot().triggers)
            .filter(move |trigger| trigger.proc_name == function)
    }

    /// Whether the file ran a statement the catalog can't model.
    pub fn is_tainted(&self) -> bool {
        self.tainted
    }

    /// Records a statement whose effects are unknown, e.g. one that doesn't parse. From then on,
    /// nothing is known to be missing.
    pub fn taint(&mut self) {
        self.tainted = true;
    }

    /// A catalog for editor features like hover and semantic tokens, which show what a name most
    /// likely refers to rather than reporting errors. Statements whose effects the catalog can't
    /// follow (`DO`, `CALL`, a statement that doesn't parse, ...) don't make its lookups unknown:
    /// it keeps answering from the database and the statements it could follow. It still only
    /// finds objects that exist there. Never use it for findings, which must be certain.
    pub fn best_effort(mut self) -> Self {
        self.best_effort = true;
        self
    }

    /// Whether lookups have to treat what they don't find as unknown, because the file ran a
    /// statement the catalog can't model.
    fn lookups_tainted(&self) -> bool {
        self.tainted && !self.best_effort
    }

    /// The result of a lookup that found nothing.
    fn not_found<T>(&self) -> Lookup<T> {
        if self.base.is_none() || self.lookups_tainted() {
            Lookup::Unknown
        } else {
            Lookup::Missing
        }
    }

    /// The database snapshot and the name the objects of `schema` have in it: the schema itself,
    /// or the one the file renamed to `schema`. `None` if the file dropped the schema or renamed
    /// it away.
    fn base_for<'a>(&'a self, schema: &'a str) -> Option<(&'a CatalogBase, &'a str)> {
        let base = self.base.as_deref()?;
        match self.renamed_schemas.get(schema) {
            Some(database_schema) => Some((base, database_schema)),
            None => (!self.dropped_schemas.contains(schema)).then_some((base, schema)),
        }
    }

    /// The name that the database schema `database_schema` has in the file, the inverse of
    /// [`Catalog::base_for`]. `None` if the file dropped it. A scan of the renames, which are few.
    fn file_schema<'a>(&'a self, database_schema: &'a str) -> Option<&'a str> {
        match self
            .renamed_schemas
            .iter()
            .find(|(_, renamed)| *renamed == database_schema)
        {
            Some((schema, _)) => Some(schema),
            None => (!self.dropped_schemas.contains(database_schema)).then_some(database_schema),
        }
    }

    fn entry_lookup<T: Clone>(&self, entry: &Entry<T>) -> Lookup<T> {
        match entry {
            Entry::Defined(value) => Lookup::Found(T::clone(value)),
            Entry::Dropped => self.not_found(),
            Entry::Unknown => Lookup::Unknown,
        }
    }

    fn relation_in(&self, schema: &str, name: &str) -> Lookup<RelationInfo> {
        if let Some(entry) = self.relations.get(&(schema, name) as &dyn KeyRef) {
            return self.entry_lookup(entry);
        }
        match self.base_for(schema) {
            Some((base, database_schema)) => {
                if let Some(relation) = base.relation(database_schema, name) {
                    let is_view = matches!(
                        relation.kind,
                        RelationKind::View | RelationKind::MaterializedView
                    );
                    let mut relation = relation.clone();
                    // It may be gone, and another one may have its name. It still is found, as a
                    // lookup in the search path would go on to the next schema otherwise.
                    let may_be_dropped = !self.best_effort
                        && (self.database_views_dropped && is_view
                            || self.database_children_dropped
                                && base.is_inheritance_child(database_schema, name));
                    if may_be_dropped
                        || self.database_columns_changed
                            && base.is_inheritance_child(database_schema, name)
                    {
                        relation.columns = None;
                    }
                    schema.clone_into(&mut relation.schema);
                    Lookup::Found(relation)
                } else if base.may_have_relation(database_schema, name) {
                    Lookup::Unknown
                } else {
                    self.not_found()
                }
            }
            None => self.not_found(),
        }
    }

    fn index_in(&self, schema: &str, name: &str) -> Lookup<IndexInfo> {
        let not_found = || {
            if self.indexes_incomplete {
                Lookup::Unknown
            } else {
                self.not_found()
            }
        };
        if let Some(entry) = self.indexes.get(&(schema, name) as &dyn KeyRef) {
            return match entry {
                Entry::Dropped => not_found(),
                entry => self.entry_lookup(entry),
            };
        }
        match self.base_for(schema) {
            Some((base, database_schema)) => match base.index(database_schema, name) {
                Some(index) => {
                    let mut index = index.clone();
                    schema.clone_into(&mut index.schema);
                    Lookup::Found(index)
                }
                None if base.may_have_index(database_schema, name) => Lookup::Unknown,
                None => not_found(),
            },
            None => not_found(),
        }
    }

    /// What the name names in the schema: a relation, an index, or a composite type. Indexes
    /// share their namespace with tables, views, sequences and composite types, but live in
    /// their own map, and a composite type is only known as a type.
    fn class_in(&self, schema: &str, name: &str) -> Lookup<ClassKind> {
        let relation = match self.relation_in(schema, name) {
            Lookup::Found(relation) => return Lookup::Found(ClassKind::Relation(relation.kind)),
            relation => relation,
        };
        let index = match self.index_in(schema, name) {
            Lookup::Found(_) => return Lookup::Found(ClassKind::Index),
            index => index,
        };
        // The row type of a relation has its name, so no sequence can.
        if let Lookup::Found(type_info) = self.type_in(schema, name)
            && type_info.kind == Some(TypeKind::Composite)
            && type_info.attributes.is_some()
        {
            return Lookup::Found(ClassKind::CompositeType);
        }
        match (relation, index) {
            (Lookup::Missing, Lookup::Missing) => Lookup::Missing,
            _ => Lookup::Unknown,
        }
    }

    fn type_in(&self, schema: &str, name: &str) -> Lookup<Arc<TypeInfo>> {
        if let Some(entry) = self.types.get(&(schema, name) as &dyn KeyRef) {
            return match entry {
                Entry::Defined(info) => Lookup::Found(Arc::clone(info)),
                Entry::Dropped => self.not_found(),
                Entry::Unknown => Lookup::Unknown,
            };
        }
        match self
            .base_for(schema)
            .and_then(|(base, database_schema)| base.type_(database_schema, name))
        {
            Some(type_info) => Lookup::Found(in_schema(type_info, schema)),
            None => self.not_found(),
        }
    }

    /// The overloads with this name in a schema. They are shared with the catalog; a database
    /// function is copied only when the file renamed its schema, so that `schema` is the new
    /// name.
    fn functions_in(&self, schema: &str, name: &str) -> Lookup<Vec<Arc<FunctionInfo>>> {
        if let Some(entry) = self.functions.get(&(schema, name) as &dyn KeyRef) {
            return match self.entry_lookup(entry) {
                Lookup::Found(overloads) if overloads.is_empty() => self.not_found(),
                lookup => lookup,
            };
        }
        match self
            .base_for(schema)
            .and_then(|(base, database_schema)| base.functions(database_schema, name))
        {
            Some(overloads) => Lookup::Found(
                overloads
                    .iter()
                    .map(|overload| {
                        if overload.schema == schema {
                            Arc::clone(overload)
                        } else {
                            let mut overload = FunctionInfo::clone(overload);
                            schema.clone_into(&mut overload.schema);
                            Arc::new(overload)
                        }
                    })
                    .collect(),
            ),
            None => self.not_found(),
        }
    }

    /// The operators with this name in a schema, of `kind` if given: those of the database,
    /// then those of the file. Only those of the kind are copied.
    fn operators_in(
        &self,
        schema: &str,
        name: &str,
        kind: Option<OperatorKind>,
    ) -> Vec<OperatorInfo> {
        self.stored_operators(schema, name)
            .iter()
            .filter(|operator| kind.is_none_or(|kind| operator.kind == kind))
            .map(|operator| {
                let mut operator = operator.clone();
                if operator.schema != schema {
                    schema.clone_into(&mut operator.schema);
                }
                operator
            })
            .collect()
    }

    /// [`Catalog::operators_in`] without copying them. Those of the database have the schema
    /// they have in the database, which a rename may have changed.
    fn stored_operators(&self, schema: &str, name: &str) -> &[OperatorInfo] {
        if !self.operators.is_empty()
            && let Some(Entry::Defined(operators)) =
                self.operators.get(&(schema, name) as &dyn KeyRef)
        {
            return operators;
        }
        let Some(base) = self.base.as_deref() else {
            return &[];
        };
        self.base_for(schema)
            .and_then(|(_, database_schema)| base.operators(database_schema, name))
            .unwrap_or_default()
    }

    /// Looks `name` up in the schemas of the search path, in order.
    fn search<T>(
        &self,
        schemas: impl IntoIterator<Item = String>,
        lookup: impl Fn(&str) -> Lookup<T>,
    ) -> Lookup<T> {
        let mut unknown = false;
        for schema in schemas {
            match lookup(&schema) {
                Lookup::Found(value) => return Lookup::Found(value),
                Lookup::Unknown => unknown = true,
                Lookup::Missing => {}
            }
        }
        if unknown {
            Lookup::Unknown
        } else {
            self.not_found()
        }
    }

    /// Looks up the relation a `RangeVar` names. An unqualified name is looked up in the search
    /// path.
    pub fn relation_of(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        search_path: &[String],
    ) -> Lookup<RelationInfo> {
        let name = QualifiedName::of_range_var(range_var);
        self.relation(name.schema, name.name, search_path)
    }

    /// Looks up a column of the relation a `RangeVar` names, see [`Catalog::relation_of`].
    /// [`Lookup::Missing`] if the relation or the column doesn't exist.
    pub fn column_of(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        column: &str,
        search_path: &[String],
    ) -> Lookup<ColumnInfo> {
        match self.relation_of(range_var, search_path) {
            Lookup::Found(relation) => relation.column(column).map(ColumnInfo::clone),
            Lookup::Missing => Lookup::Missing,
            Lookup::Unknown => Lookup::Unknown,
        }
    }

    /// The schema and name of the relation a `RangeVar` names: the relation or index it resolves
    /// to, or, if the catalog doesn't know one, where `CREATE TABLE` would create it.
    pub fn relation_name_of(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        search_path: &[String],
    ) -> (String, String) {
        let name = QualifiedName::of_range_var(range_var);
        match self.existing_relation_name(name, search_path) {
            Some(key) => key,
            None if range_var.relpersistence == "t" => key("pg_temp", &range_var.relname),
            None => self.creation_key(name, search_path),
        }
    }

    /// The schema and name of the relation or index that `name` resolves to, if the catalog knows
    /// one.
    fn existing_relation_name(&self, name: QualifiedName, search_path: &[String]) -> Option<Key> {
        let in_schema = |schema: &str| {
            self.class_in(schema, name.name)
                .map(|_| key(schema, name.name))
        };
        match name.schema {
            Some(schema) => in_schema(schema),
            None => self.search(relation_search_path(search_path), in_schema),
        }
        .found()
    }

    /// The table whose `ACCESS EXCLUSIVE` lock a statement needs that changes the relation `name`:
    /// the table of an index, or else the relation itself. `None` if the catalog doesn't know it.
    pub(crate) fn locked_relation(
        &self,
        name: QualifiedName,
        search_path: &[String],
    ) -> Option<Key> {
        let relation = self.existing_relation_name(name, search_path)?;
        match self.index_in(&relation.0, &relation.1) {
            Lookup::Found(index) => Some((index.schema, index.table)),
            _ => Some(relation),
        }
    }

    /// A relation with its partitions and inheritance children, as far as the file created or
    /// attached them, which statements on the relation lock too.
    pub(crate) fn relation_tree(&self, relation: Key) -> Vec<Key> {
        self.with_descendants(relation)
    }

    /// The tables that the relation inherits from or is a partition of, as far as the file created
    /// or attached it. O(inheritance edges of the file).
    pub(crate) fn parents<'a>(&'a self, relation: &'a Key) -> impl Iterator<Item = &'a Key> {
        self.children
            .iter()
            .filter(move |(_, children)| children.contains(relation))
            .map(|(parent, _)| parent)
    }

    /// Where `RENAME` or `SET SCHEMA` moved a relation or index from: the first schema of the search
    /// path, or that of its name, for which `is_moved` holds and that no longer has it.
    pub(crate) fn moved_relation_name(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        search_path: &[String],
        is_moved: impl Fn(&str, &str) -> bool,
    ) -> Option<Key> {
        let name = QualifiedName::of_range_var(range_var);
        let schemas: Vec<String> = match name.schema {
            Some(schema) => vec![schema.to_owned()],
            None => relation_search_path(search_path).collect(),
        };
        schemas
            .into_iter()
            .find(|schema| {
                is_moved(schema, name.name) && self.class_in(schema, name.name).found().is_none()
            })
            .map(|schema| (schema, name.name.to_owned()))
    }

    /// Whether the last statement applied was a no-op because of `IF NOT EXISTS`, like `CREATE
    /// TABLE IF NOT EXISTS` of a table that is known to exist. If the catalog doesn't know
    /// whether the object exists, the statement may have created it and this is `false`.
    pub(crate) fn skipped_existing(&self) -> bool {
        self.skipped_existing
    }

    /// Whether the relation a `RangeVar` names is known to be a partitioned table.
    pub fn is_partitioned_table(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        search_path: &[String],
    ) -> bool {
        self.relation_of(range_var, search_path)
            .found()
            .is_some_and(|relation| relation.kind == RelationKind::PartitionedTable)
    }

    /// Looks up an index. With `schema: None`, the search path is used, like for relations.
    pub fn index(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Lookup<IndexInfo> {
        match schema {
            Some(schema) => self.index_in(schema, name),
            None => self.search(relation_search_path(search_path), |schema| {
                self.index_in(schema, name)
            }),
        }
    }

    /// Looks up the index that a name list names, like the objects of `DROP INDEX`.
    pub(crate) fn index_of(
        &self,
        names: &[pgls_query::protobuf::Node],
        search_path: &[String],
    ) -> Lookup<IndexInfo> {
        match QualifiedName::of(names) {
            Some(name) => self.index(name.schema, name.name, search_path),
            None => Lookup::Unknown,
        }
    }

    /// Looks up the table or materialized view an index is on.
    pub(crate) fn index_table(&self, index: &IndexInfo) -> Lookup<RelationInfo> {
        self.relation_in(&index.schema, &index.table)
    }

    /// Whether an index is on a partitioned table, which makes it a partitioned index.
    pub fn index_is_partitioned(&self, index: &IndexInfo) -> Lookup<bool> {
        self.index_table(index)
            .map(|table| table.kind == RelationKind::PartitionedTable)
    }

    /// Whether the index that a name list names is known to be on a partitioned table, which
    /// makes it a partitioned index.
    pub fn is_partitioned_index(
        &self,
        names: &[pgls_query::protobuf::Node],
        search_path: &[String],
    ) -> bool {
        self.is_partitioned(self.index_of(names, search_path))
    }

    /// Whether the index a `RangeVar` names, like the index of `REINDEX INDEX`, is known to be a
    /// partitioned index.
    pub fn is_partitioned_index_of(
        &self,
        range_var: &pgls_query::protobuf::RangeVar,
        search_path: &[String],
    ) -> bool {
        let name = QualifiedName::of_range_var(range_var);
        self.is_partitioned(self.index(name.schema, name.name, search_path))
    }

    fn is_partitioned(&self, index: Lookup<IndexInfo>) -> bool {
        index
            .found()
            .is_some_and(|index| self.index_is_partitioned(&index) == Lookup::Found(true))
    }

    fn type_key(&self, schema: Option<&str>, name: &str, search_path: &[String]) -> Option<Key> {
        self.type_(schema, name, search_path)
            .found()
            .map(|type_info| (type_info.schema.clone(), type_info.name.clone()))
    }

    /// Finds the schema that holds the functions with this name, if any.
    fn function_key(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Option<Key> {
        match schema {
            Some(schema) => Some(key(schema, name)),
            None => function_search_path(search_path)
                .find(|schema| matches!(self.functions_in(schema, name), Lookup::Found(_)))
                .map(|schema| (schema, name.to_owned())),
        }
    }
}

/// The schemas searched for an operator: its own, or those of the search path.
fn operator_schemas(schema: Option<&str>, search_path: &[String]) -> Vec<String> {
    match schema {
        Some(schema) => vec![schema.to_owned()],
        None => function_search_path(search_path).collect(),
    }
}

fn key(schema: &str, name: &str) -> Key {
    (schema.to_owned(), name.to_owned())
}

/// The type of the database, seen in `schema`: the schema it was renamed to, if the file renamed
/// it. Copies it only then.
fn in_schema(info: &Arc<TypeInfo>, schema: &str) -> Arc<TypeInfo> {
    if info.schema == schema {
        return Arc::clone(info);
    }
    let mut info = TypeInfo::clone(info);
    schema.clone_into(&mut info.schema);
    Arc::new(info)
}

/// A [`Key`], owned or borrowed. Maps keyed by [`Key`] can be read with a borrowed
/// `&(schema, name) as &dyn KeyRef`, without allocating the key: lookups run several times per
/// name of every statement.
pub(super) trait KeyRef {
    fn parts(&self) -> (&str, &str);
}

impl<A: AsRef<str>, B: AsRef<str>> KeyRef for (A, B) {
    fn parts(&self) -> (&str, &str) {
        (self.0.as_ref(), self.1.as_ref())
    }
}

impl<'a> std::borrow::Borrow<dyn KeyRef + 'a> for Key {
    fn borrow(&self) -> &(dyn KeyRef + 'a) {
        self
    }
}

/// Hashes like [`Key`]: a tuple hashes its fields in order, and `String` hashes like `str`.
impl std::hash::Hash for dyn KeyRef + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let (schema, name) = self.parts();
        schema.hash(state);
        name.hash(state);
    }
}

impl PartialEq for dyn KeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn KeyRef + '_ {}

/// Schemas searched for relations and types: `pg_temp` and `pg_catalog` come first unless the
/// search path lists them explicitly. Port of [`finalNamespacePath`].
///
/// [`finalNamespacePath`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4201
fn relation_search_path(search_path: &[String]) -> impl Iterator<Item = String> + '_ {
    let implicit = ["pg_temp", "pg_catalog"]
        .into_iter()
        .filter(|schema| !search_path.iter().any(|s| s == schema))
        .map(str::to_owned);
    implicit.chain(explicit_schemas(search_path))
}

/// Schemas searched for functions: `pg_catalog` comes first unless listed explicitly
/// ([`finalNamespacePath`]), and `pg_temp` is never searched ([`FuncnameGetCandidates`]).
///
/// [`finalNamespacePath`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4201
/// [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1192
fn function_search_path(search_path: &[String]) -> impl Iterator<Item = String> + '_ {
    let implicit = (!search_path.iter().any(|s| s == "pg_catalog")).then(|| "pg_catalog".into());
    implicit
        .into_iter()
        .chain(explicit_schemas(search_path).filter(|schema| schema != "pg_temp"))
}

/// The explicit search path entries. `$user` is skipped: we don't know the role the file runs
/// as, and a schema named after it rarely exists.
fn explicit_schemas(search_path: &[String]) -> impl Iterator<Item = String> + '_ {
    search_path
        .iter()
        .filter(|schema| schema.as_str() != "$user")
        .cloned()
}

/// Read-only lookups in the catalog as it is before the statement being analysed.
///
/// All `search_path` arguments are the explicit search path of the session. The lookups
/// apply Postgres' implicit rules on top of it: `pg_catalog` is searched first unless it is
/// listed explicitly, and `pg_temp` is searched first for relations and types (never for
/// functions) unless it is listed explicitly ([`finalNamespacePath`], [`FuncnameGetCandidates`]).
///
/// [`finalNamespacePath`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4201
/// [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1192
impl Catalog {
    /// Looks up a relation. With `schema: None`, the search path is used.
    pub fn relation(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Lookup<RelationInfo> {
        match schema {
            Some(schema) => self.relation_in(schema, name),
            None => self.search(relation_search_path(search_path), |schema| {
                self.relation_in(schema, name)
            }),
        }
    }

    /// Looks up what a name of the namespace of relations names, like the `regclass` input
    /// does. With `schema: None`, the search path is used.
    pub fn class(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Lookup<ClassKind> {
        match schema {
            Some(schema) => self.class_in(schema, name),
            None => self.search(relation_search_path(search_path), |schema| {
                self.class_in(schema, name)
            }),
        }
    }

    /// Looks up a role. Never `Missing`, since roles that the file creates aren't followed.
    pub fn role(&self, name: &str) -> Lookup<()> {
        // The file can create and drop roles, which the catalog doesn't follow.
        match &self.base {
            Some(base) if base.has_role(name) => Lookup::Found(()),
            _ => Lookup::Unknown,
        }
    }

    /// Looks up a schema. `pg_temp` and `pg_catalog` always exist. A schema that the user has no
    /// privileges on is unknown.
    pub fn schema(&self, name: &str) -> Lookup<()> {
        if name == "pg_catalog" || name == "pg_temp" {
            return Lookup::Found(());
        }
        match self.schemas.get(name) {
            Some(true) => Lookup::Found(()),
            Some(false) => self.not_found(),
            None if self
                .base_for(name)
                .is_some_and(|(base, database_schema)| base.has_schema(database_schema)) =>
            {
                Lookup::Found(())
            }
            None if self.is_hidden_schema(name) => Lookup::Unknown,
            None => self.not_found(),
        }
    }

    /// Whether the schema is one of the database that the user has no privileges on.
    fn is_hidden_schema(&self, name: &str) -> bool {
        self.base_for(name)
            .is_some_and(|(base, database_schema)| base.is_hidden_schema(database_schema))
    }

    /// Returns all overloads with this name that are visible. With `schema: None`, all schemas
    /// on the search path are considered.
    pub fn functions(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Lookup<Vec<Arc<FunctionInfo>>> {
        if let Some(schema) = schema {
            return self.functions_in(schema, name);
        }

        // Overload resolution considers every schema of the search path, so collect them all.
        let mut overloads = Vec::new();
        let mut unknown = false;
        for schema in function_search_path(search_path) {
            match self.functions_in(&schema, name) {
                Lookup::Found(found) => overloads.extend(found),
                Lookup::Unknown => unknown = true,
                Lookup::Missing => {}
            }
        }

        if unknown {
            Lookup::Unknown
        } else if overloads.is_empty() {
            self.not_found()
        } else {
            Lookup::Found(overloads)
        }
    }

    /// The function of the database snapshot whose `pg_proc.oid` is `id`, like
    /// [`FunctionInfo::id`], with its language and definition. The file's changes to it aren't
    /// followed.
    pub fn database_function(&self, id: i64) -> Option<&crate::Function> {
        self.base.as_deref()?.function_by_id(id)
    }

    /// Whether `call` returns a row: whether the procedure it calls has output arguments, which
    /// make its result type `record` ([`UtilityReturnsTuples`]). Known when every function of its
    /// name is a procedure with a known signature and they agree, whichever the call selects.
    /// `None` otherwise, like when one of them is a function, which `CALL` rejects.
    ///
    /// [`UtilityReturnsTuples`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2048
    pub fn call_returns_tuples(&self, call: &CallStmt, search_path: &[String]) -> Option<bool> {
        let QualifiedName { schema, name, .. } =
            QualifiedName::of(&call.funccall.as_ref()?.funcname)?;
        let overloads = self.functions(schema, name, search_path).found()?;
        let mut returns = overloads.iter().map(|overload| {
            let signature = overload
                .signature
                .as_ref()
                .filter(|_| overload.kind == FunctionKind::Procedure)?;
            Some(
                signature
                    .arguments
                    .iter()
                    .any(|argument| argument.mode.is_output()),
            )
        });
        let first = returns.next()??;
        returns
            .all(|returns| returns == Some(first))
            .then_some(first)
    }

    /// Looks up a type by its internal name (e.g. `int4`, not `integer`). With `schema: None`,
    /// the search path is used.
    pub fn type_(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Lookup<Arc<TypeInfo>> {
        match schema {
            Some(schema) => self.type_in(schema, name),
            None => self.search(relation_search_path(search_path), |schema| {
                self.type_in(schema, name)
            }),
        }
    }

    /// Looks up a type by identity.
    pub fn type_by_id(&self, id: &TypeId) -> Lookup<Arc<TypeInfo>> {
        match id {
            TypeId::Snapshot(_) => self
                .base
                .as_ref()
                .and_then(|b| b.type_by_id(id))
                .map(|info| match self.file_schema(&info.schema) {
                    Some(schema) => in_schema(info, schema),
                    None => Arc::clone(info),
                })
                .map(Lookup::Found)
                .unwrap_or_else(|| self.not_found()),
            TypeId::File(id) => self
                .types
                .by_id(*id)
                .map(|info| Lookup::Found(Arc::clone(info)))
                .unwrap_or_else(|| self.not_found()),
        }
    }

    /// Looks up a direct cast.
    pub fn cast(&self, source: &TypeId, target: &TypeId) -> Lookup<CastInfo> {
        let Some(base) = self.base.as_ref() else {
            return Lookup::Unknown;
        };
        if self.lookups_tainted() || self.casts_incomplete {
            return Lookup::Unknown;
        }
        base.cast(source, target)
    }

    /// The functions with this name that are visible, and whether they are all of them.
    pub fn function_candidates(
        &self,
        schema: Option<&str>,
        name: &str,
        search_path: &[String],
    ) -> Candidates<Arc<FunctionInfo>> {
        let schemas: Vec<String> = match schema {
            Some(schema) => vec![schema.to_owned()],
            None => function_search_path(search_path).collect(),
        };
        let mut items = Vec::new();
        let mut complete = !self.lookups_tainted()
            && self
                .base
                .as_ref()
                .is_some_and(|b| b.snapshot().typing_metadata);
        for schema in schemas {
            match self.functions_in(&schema, name) {
                Lookup::Found(found) => {
                    if found.iter().any(|function| {
                        function.origin == crate::lookup::Origin::File
                            && function.signature.is_none()
                    }) {
                        complete = false;
                    }
                    items.extend(found);
                }
                Lookup::Missing => {}
                Lookup::Unknown => complete = false,
            }
        }
        Candidates { items, complete }
    }

    /// The operators of this kind with this name that are visible, and whether they are all of
    /// them.
    pub fn operator_candidates(
        &self,
        schema: Option<&str>,
        name: &str,
        kind: OperatorKind,
        search_path: &[String],
    ) -> Candidates<OperatorInfo> {
        let Some(base) = self.base.as_ref() else {
            return Candidates {
                items: vec![],
                complete: false,
            };
        };
        let schemas = operator_schemas(schema, search_path);
        let items = schemas
            .iter()
            .flat_map(|s| self.operators_in(s, name, Some(kind)))
            .collect();
        Candidates {
            items,
            complete: self.operators_complete(base, &schemas, name),
        }
    }

    /// Whether the catalog knows all operators with this name in these schemas.
    fn operators_complete(&self, base: &CatalogBase, schemas: &[String], name: &str) -> bool {
        !self.lookups_tainted()
            && !self.operators_incomplete
            && base.snapshot().typing_metadata
            && !schemas.iter().any(|s| {
                self.base_for(s).is_some_and(|(base, database_schema)| {
                    base.has_operator_of_unknown_kind(database_schema, name)
                })
            })
    }

    /// The operator with this name and exactly these argument types: in `name`'s schema, or in the
    /// first schema of the search path that has one. Shell operators too. Port of
    /// [`OpernameGetOprid`].
    ///
    /// [`OpernameGetOprid`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1785
    fn operator(
        &self,
        name: QualifiedName,
        left: Option<&TypeId>,
        right: &TypeId,
        search_path: &[String],
    ) -> Lookup<OperatorInfo> {
        let schemas = operator_schemas(name.schema, search_path);
        if !self
            .base
            .as_deref()
            .is_some_and(|base| self.operators_complete(base, &schemas, name.name))
        {
            return Lookup::Unknown;
        }
        for schema in schemas {
            if let Some(operator) = self
                .stored_operators(&schema, name.name)
                .iter()
                .find(|operator| operator.has_arguments(left, right))
            {
                return Lookup::Found(OperatorInfo {
                    schema,
                    ..operator.clone()
                });
            }
        }
        Lookup::Missing
    }

    /// The operator that `DROP OPERATOR` or `ALTER OPERATOR` names with its argument types, like
    /// [`LookupOperWithArgs`]. Unknown if we don't know an argument type.
    ///
    /// [`LookupOperWithArgs`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_oper.c#L133
    fn operator_with_args(
        &self,
        object: &pgls_query::protobuf::ObjectWithArgs,
        search_path: &[String],
    ) -> Lookup<OperatorInfo> {
        let Some(name) = QualifiedName::of(&object.objname) else {
            return Lookup::Unknown;
        };
        // `NONE` is an argument without a node.
        let argument = |node: &pgls_query::protobuf::Node| match node.node.as_ref() {
            None => Some(None),
            Some(pgls_query::NodeEnum::TypeName(type_name)) => {
                crate::typing::normalize_type_name(self, type_name, search_path)
                    .0
                    .map(Some)
            }
            Some(_) => None,
        };
        let [left, right] = object.objargs.as_slice() else {
            return Lookup::Unknown;
        };
        match (argument(left), argument(right)) {
            (Some(left), Some(Some(right))) => {
                self.operator(name, left.as_ref(), &right, search_path)
            }
            _ => Lookup::Unknown,
        }
    }

    /// Returns the server version when available.
    pub fn server_version_num(&self) -> Option<i64> {
        self.base
            .as_ref()
            .and_then(|b| b.snapshot().version.version_num)
    }

    /// The database's `plpgsql.variable_conflict` setting, as the snapshot read it. `None` without
    /// a database snapshot, or if it didn't read the setting.
    pub fn plpgsql_variable_conflict(&self) -> Option<&str> {
        self.base
            .as_ref()?
            .snapshot()
            .version
            .plpgsql_variable_conflict
            .as_deref()
    }

    /// What a lookup of each type of [`Polymorphic::ALL`] in `pg_catalog` finds, in its order,
    /// like `type_(Some("pg_catalog"), name, &[])` with its identity. Uses the identities the
    /// database snapshot looked up once, and looks up only the types the file changed.
    pub(crate) fn polymorphic_types(&self) -> [Lookup<Option<TypeId>>; 12] {
        let lookup = |name| self.type_in("pg_catalog", name).map(|info| info.id.clone());
        // When the file renamed or dropped `pg_catalog`, or renamed another schema to it, its
        // types aren't those of the snapshot's `pg_catalog`.
        let Some(base) = self.base.as_deref().filter(|_| {
            !self.renamed_schemas.contains_key("pg_catalog")
                && !self.dropped_schemas.contains("pg_catalog")
        }) else {
            return Polymorphic::ALL.map(|polymorphic| lookup(polymorphic.name()));
        };
        let mut in_base = base.polymorphic_types().iter();
        Polymorphic::ALL.map(|polymorphic| {
            let in_base = in_base.next();
            if !self.types.is_empty()
                && self
                    .types
                    .contains_key(&("pg_catalog", polymorphic.name()) as &dyn KeyRef)
            {
                return lookup(polymorphic.name());
            }
            match in_base {
                Some(Some(id)) => Lookup::Found(id.clone()),
                _ => self.not_found(),
            }
        })
    }

    /// The identity of the builtin type `pg_catalog.<name>`, if it is known.
    pub fn builtin_type(&self, name: &str) -> Option<TypeId> {
        self.type_in("pg_catalog", name).found()?.id.clone()
    }

    /// Whether the server runs Postgres `major` or later, like `server_version_at_least(12)`.
    /// `None` when the version is not known. Since Postgres 10, `server_version_num` is the major
    /// version times 10000 plus the minor version.
    pub fn server_version_at_least(&self, major: i64) -> Option<bool> {
        self.server_version_num()
            .map(|version| version >= major * 10_000)
    }
}
