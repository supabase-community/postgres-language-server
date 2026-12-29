//! Applying the effects of statements to the catalog, one module per statement, like the nodes
//! of `pgls_pretty_print`.
//!
//! Only DDL that creates, alters, renames, or drops relations, columns, types, functions,
//! schemas, or indexes is modelled. Statements that may change these in ways we can't follow
//! taint the catalog. Everything else (DML, `SET`, grants, comments, policies, triggers,
//! constraints, ...) has no effect on name resolution and is ignored.
//!
//! Known gaps, which only hide errors unless the text says otherwise:
//! - `CASCADE` makes dependents unknown only when they are the partitions, inheritance children or
//!   views of a dropped relation, the typed tables of a dropped type, or in a table that drops a
//!   column, its generated columns. Other dependents stay, like the columns of a dropped type,
//!   the views of a dropped column or what uses the objects of a dropped schema, so an object that reuses the name of one may be reported.
//! - `DROP EXTENSION` does not drop the extension's objects.
//! - After a file changes the columns of a database table, the columns of every partition and
//!   inheritance child in the database are unknown: we don't know which parent each belongs to.
//! - `ALTER TYPE ... ATTRIBUTE ... CASCADE` does not update typed tables (`CREATE TABLE ... OF
//!   type`) that exist only in the database, so it could report one of their columns as missing.
//! - Only indexes created with `CREATE INDEX` and a name are tracked. Once the file may have
//!   created others (constraints, partitions, generated names), no index is known to be missing.
//!   We don't know which constraints have an index, so `RENAME CONSTRAINT` and
//!   `DROP CONSTRAINT` make the index with the constraint's name unknown, and we don't know
//!   which partition indexes are attached to an index, so dropping the index of a partitioned
//!   table makes the indexes of all partitions unknown. We don't know the columns of the indexes
//!   of the database, so `DROP COLUMN` makes those of the table and its children unknown.

mod alter_enum_stmt;
mod alter_function_stmt;
mod alter_object_schema_stmt;
mod alter_table_stmt;
mod composite_type_stmt;
mod create_domain_stmt;
mod create_enum_stmt;
mod create_extension_stmt;
mod create_foreign_table_stmt;
mod create_function_stmt;
mod create_range_stmt;
mod create_schema_stmt;
mod create_seq_stmt;
mod create_stmt;
mod create_table_as_stmt;
mod define_stmt;
mod drop_stmt;
mod index_stmt;
mod into_clause;
mod rename_stmt;
mod select_stmt;
mod transaction_stmt;
mod view_stmt;

use pgls_query::NodeEnum;

use crate::typing::TypedColumn;

use super::Catalog;

use alter_enum_stmt::apply_alter_enum_stmt;
use alter_function_stmt::apply_alter_function_stmt;
use alter_object_schema_stmt::apply_alter_object_schema_stmt;
use alter_table_stmt::apply_alter_table_stmt;
use composite_type_stmt::apply_composite_type_stmt;
use create_domain_stmt::apply_create_domain_stmt;
use create_enum_stmt::apply_create_enum_stmt;
use create_extension_stmt::apply_create_extension_stmt;
use create_foreign_table_stmt::apply_create_foreign_table_stmt;
use create_function_stmt::apply_create_function_stmt;
use create_range_stmt::apply_create_range_stmt;
use create_schema_stmt::apply_create_schema_stmt;
use create_seq_stmt::apply_create_seq_stmt;
use create_stmt::apply_create_stmt;
use create_table_as_stmt::apply_create_table_as_stmt;
use define_stmt::apply_define_stmt;
use drop_stmt::apply_drop_stmt;
use index_stmt::{apply_index_stmt, creates_implicit_indexes};
use rename_stmt::apply_rename_stmt;
use select_stmt::apply_select_stmt;
use transaction_stmt::apply_transaction_stmt;
use view_stmt::apply_view_stmt;

impl Catalog {
    /// Applies the effects of a top-level statement, executed with the given search path.
    ///
    /// `output` is the output columns of the statement's query, for a view, `CREATE TABLE AS`
    /// or `SELECT INTO`: the output of the statement's resolution against this catalog
    /// (`pgls_resolve::Resolution::output`). Without them, the columns of the relation are
    /// unknown.
    /// Views among the elements of `CREATE SCHEMA` have unknown columns.
    pub fn apply(
        &mut self,
        stmt: &NodeEnum,
        search_path: &[String],
        output: Option<&[TypedColumn]>,
    ) {
        let c = self;
        c.skipped_existing = false;
        if creates_implicit_indexes(stmt) {
            c.indexes_incomplete = true;
        }
        match stmt {
            NodeEnum::CreateSchemaStmt(n) => apply_create_schema_stmt(c, n, search_path),
            NodeEnum::CreateStmt(n) => apply_create_stmt(c, n, search_path),
            NodeEnum::CreateForeignTableStmt(n) => {
                apply_create_foreign_table_stmt(c, n, search_path)
            }
            NodeEnum::CreateTableAsStmt(n) => apply_create_table_as_stmt(c, n, search_path, output),
            NodeEnum::SelectStmt(n) => apply_select_stmt(c, n, search_path, output),
            NodeEnum::ViewStmt(n) => apply_view_stmt(c, n, search_path, output),
            NodeEnum::CreateSeqStmt(n) => apply_create_seq_stmt(c, n, search_path),
            NodeEnum::CompositeTypeStmt(n) => apply_composite_type_stmt(c, n, search_path),
            NodeEnum::CreateEnumStmt(n) => apply_create_enum_stmt(c, n, search_path),
            NodeEnum::CreateDomainStmt(n) => apply_create_domain_stmt(c, n, search_path),
            NodeEnum::CreateRangeStmt(n) => apply_create_range_stmt(c, n, search_path),
            NodeEnum::DefineStmt(n) => apply_define_stmt(c, n, search_path),
            NodeEnum::CreateFunctionStmt(n) => apply_create_function_stmt(c, n, search_path),
            NodeEnum::AlterFunctionStmt(n) => apply_alter_function_stmt(c, n, search_path),
            NodeEnum::IndexStmt(n) => apply_index_stmt(c, n, search_path),
            NodeEnum::AlterTableStmt(n) => apply_alter_table_stmt(c, n, search_path),
            NodeEnum::AlterEnumStmt(n) => apply_alter_enum_stmt(c, n, search_path),
            NodeEnum::RenameStmt(n) => apply_rename_stmt(c, n, search_path),
            NodeEnum::AlterObjectSchemaStmt(n) => apply_alter_object_schema_stmt(c, n, search_path),
            NodeEnum::DropStmt(n) => apply_drop_stmt(c, n, search_path),
            NodeEnum::CreateCastStmt(_) => c.casts_incomplete = true,
            // `ALTER OPERATOR ... SET` changes its estimators, commutator and negator, which we
            // don't model, and makes no shells: `AlterOperator` rejects a commutator or negator
            // that doesn't exist.
            NodeEnum::AlterOperatorStmt(_) => {}
            NodeEnum::TransactionStmt(n) => apply_transaction_stmt(c, n),
            NodeEnum::CreateExtensionStmt(n) => apply_create_extension_stmt(c, n),
            // These run arbitrary code or create objects we can't see.
            NodeEnum::DoStmt(_)
            | NodeEnum::CallStmt(_)
            | NodeEnum::ExecuteStmt(_)
            | NodeEnum::ImportForeignSchemaStmt(_)
            | NodeEnum::AlterExtensionStmt(_)
            | NodeEnum::AlterExtensionContentsStmt(_) => c.tainted = true,
            _ => {}
        }
    }
}
