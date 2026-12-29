use pgls_query::QualifiedName;
use pgls_query::{
    NodeEnum,
    protobuf::{DropBehavior, ObjectType, RangeVar, RenameStmt},
};

use crate::catalog::Catalog;
use crate::lookup::{ColumnInfo, RelationInfo};

/// `ALTER ... RENAME`. Models [`ExecRenameStmt`], with [`RenameRelation`] for relations,
/// [`renameatt`] for columns and [`Catalog::rename_schema`] for schemas.
///
/// [`ExecRenameStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/alter.c#L373
/// [`RenameRelation`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L4215
/// [`renameatt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L4018
pub(super) fn apply_rename_stmt(c: &mut Catalog, n: &RenameStmt, search_path: &[String]) {
    let object = n.object.as_deref().and_then(|object| object.node.as_ref());
    match n.rename_type() {
        ObjectType::ObjectTable
        | ObjectType::ObjectView
        | ObjectType::ObjectMatview
        | ObjectType::ObjectForeignTable
        | ObjectType::ObjectSequence => {
            if let Some(range_var) = &n.relation {
                // `ALTER TABLE` can rename indexes too.
                let relation = c.relation_of(range_var, search_path);
                if !relation.is_missing() {
                    c.move_relation(range_var, None, Some(&n.newname), search_path);
                }
                if relation.found().is_none() {
                    c.rename_index(range_var, &n.newname, search_path);
                }
            }
        }
        ObjectType::ObjectIndex => {
            if let Some(range_var) = &n.relation {
                c.rename_index(range_var, &n.newname, search_path);
            }
        }
        // `RENAME CONSTRAINT` also renames the index of a primary key, unique or exclusion
        // constraint (`rename_constraint_internal`). We don't know which constraints have an
        // index, so the index with the old name becomes unknown. The new name is unknown already,
        // see `creates_implicit_indexes`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L4138
        ObjectType::ObjectTabconstraint => {
            if let Some(table) = n
                .relation
                .as_ref()
                .and_then(|range_var| c.relation_of(range_var, search_path).found())
            {
                c.mark_index_unknown(&table.schema, &n.subname);
            }
        }
        ObjectType::ObjectColumn => {
            if let Some(range_var) = &n.relation {
                rename_column(c, range_var, &n.subname, &n.newname, search_path);
            }
        }
        ObjectType::ObjectAttribute => {
            if let Some(range_var) = &n.relation {
                let name = QualifiedName::of_range_var(range_var);
                let type_key = c.type_key(name.schema, name.name, search_path);
                c.change_type(name, search_path, |_, type_info| {
                    rename_in(&mut type_info.attributes, &n.subname, &n.newname);
                });
                // Without `CASCADE`, Postgres rejects it if the type has typed tables.
                if n.behavior() == DropBehavior::DropCascade
                    && let Some(type_key) = type_key
                {
                    for table in c.typed_tables(&type_key) {
                        rename_column_of(c, &table, &n.subname, &n.newname);
                    }
                }
            }
        }
        ObjectType::ObjectType | ObjectType::ObjectDomain => {
            if let Some(NodeEnum::List(list)) = object
                && let Some(name) = QualifiedName::of(&list.items)
            {
                c.move_type(name, None, Some(&n.newname), search_path);
            }
        }
        ObjectType::ObjectFunction
        | ObjectType::ObjectProcedure
        | ObjectType::ObjectRoutine
        | ObjectType::ObjectAggregate => {
            if let Some(NodeEnum::ObjectWithArgs(function)) = object {
                c.move_function(function, None, Some(&n.newname), search_path);
            }
        }
        ObjectType::ObjectSchema => c.rename_schema(&n.subname, &n.newname),
        _ => {}
    }
}

fn rename_column(
    c: &mut Catalog,
    range_var: &RangeVar,
    old_name: &str,
    new_name: &str,
    search_path: &[String],
) {
    let Some(relation) = c.relation_of(range_var, search_path).found() else {
        return;
    };
    rename_column_of(c, &relation, old_name, new_name);
}

fn rename_column_of(c: &mut Catalog, relation: &RelationInfo, old_name: &str, new_name: &str) {
    c.change_columns(relation, |_, columns, _| {
        rename_in(columns, old_name, new_name)
    });
    c.rename_index_column(relation, old_name, new_name);
}

fn rename_in(columns: &mut Option<Vec<ColumnInfo>>, old_name: &str, new_name: &str) {
    if let Some(column) = columns
        .iter_mut()
        .flatten()
        .find(|column| column.name == old_name)
    {
        column.name = new_name.to_owned();
    }
}
