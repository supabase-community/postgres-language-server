use crate::{
    NodeEnum,
    protobuf::{Node, ObjectType, ObjectWithArgs, TypeName},
};

impl ObjectWithArgs {
    /// The types of the input arguments that identify the function, or `None` if the statement
    /// doesn't list them, like `ALTER FUNCTION f`.
    pub fn input_types(&self) -> Option<impl Iterator<Item = &TypeName> + Clone> {
        (!self.args_unspecified).then(|| {
            self.objargs.iter().filter_map(|arg| match &arg.node {
                Some(NodeEnum::TypeName(ty)) => Some(ty),
                _ => None,
            })
        })
    }
}

impl NodeEnum {
    /// The functions and procedures that an `ALTER FUNCTION`, `ALTER PROCEDURE` or
    /// `ALTER ROUTINE` changes, renames (`RENAME TO`) or moves (`SET SCHEMA`), or that a
    /// `DROP FUNCTION`, `DROP PROCEDURE` or `DROP ROUTINE` drops. Other statements have none.
    pub fn function_objects(&self) -> impl Iterator<Item = &ObjectWithArgs> {
        let is_function = |object_type: ObjectType| {
            matches!(
                object_type,
                ObjectType::ObjectFunction
                    | ObjectType::ObjectProcedure
                    | ObjectType::ObjectRoutine
            )
        };
        let (function, objects): (Option<&ObjectWithArgs>, &[Node]) = match self {
            NodeEnum::AlterFunctionStmt(alter) => (alter.func.as_ref(), &[]),
            NodeEnum::RenameStmt(rename) if is_function(rename.rename_type()) => (
                None,
                rename
                    .object
                    .as_deref()
                    .map(std::slice::from_ref)
                    .unwrap_or_default(),
            ),
            NodeEnum::AlterObjectSchemaStmt(stmt) if is_function(stmt.object_type()) => (
                None,
                stmt.object
                    .as_deref()
                    .map(std::slice::from_ref)
                    .unwrap_or_default(),
            ),
            NodeEnum::DropStmt(drop) if is_function(drop.remove_type()) => (None, &drop.objects),
            _ => (None, &[]),
        };
        function
            .into_iter()
            .chain(objects.iter().filter_map(|object| match &object.node {
                Some(NodeEnum::ObjectWithArgs(object)) => Some(object),
                _ => None,
            }))
    }
}
