use pgls_query::{NameParts, QualifiedName};
use pgls_query::{
    NodeEnum,
    protobuf::{
        CreateFunctionStmt, DropStmt, FunctionParameterMode as Mode, Node, ObjectType, TypeName,
    },
};

use crate::Behavior;
use crate::catalog::{Catalog, overlay::function_info};
use crate::lookup::{ColumnInfo, FunctionKind};
use crate::typing::{Decision, Polymorphic, TypeId, is_valid_polymorphic_signature};

/// `CREATE FUNCTION` and `CREATE PROCEDURE` add an overload. Models [`CreateFunction`], with the parameter
/// checks of [`interpret_function_parameter_list`] and the result checks of [`ProcedureCreate`].
///
/// [`CreateFunction`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L1026
/// [`interpret_function_parameter_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L183
/// [`ProcedureCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L98
pub(super) fn apply_create_function_stmt(
    c: &mut Catalog,
    n: &CreateFunctionStmt,
    search_path: &[String],
) {
    let Some(name) = QualifiedName::of(&n.funcname) else {
        return;
    };
    let (schema, name) = c.creation_key(name, search_path);

    let mut inputs = 0;
    let mut defaults = 0;
    let mut variadic = false;
    let mut outputs = Vec::new();
    let mut arguments = Vec::new();
    let mut output_arguments = Vec::new();
    for (position, parameter) in n.parameters.iter().enumerate() {
        let Some(NodeEnum::FunctionParameter(parameter)) = &parameter.node else {
            continue;
        };
        let mode = parameter.mode();
        if matches!(
            mode,
            Mode::FuncParamOut | Mode::FuncParamInout | Mode::FuncParamTable
        ) {
            let argument_type = parameter
                .arg_type
                .as_ref()
                .and_then(|ty| crate::typing::normalize_type_name(c, ty, search_path).0);
            outputs.push(ColumnInfo::new(
                parameter.name.clone(),
                parameter
                    .arg_type
                    .as_ref()
                    .and_then(QualifiedName::of_type_name)
                    .map(|name| name.name.to_owned()),
                argument_type.clone().map(crate::typing::Type::Named),
            ));
        }
        let argument_type = parameter
            .arg_type
            .as_ref()
            .and_then(|ty| crate::typing::normalize_type_name(c, ty, search_path).0);
        let argument_mode = match mode {
            Mode::FuncParamInout => crate::FunctionArgumentMode::InOut,
            Mode::FuncParamVariadic => crate::FunctionArgumentMode::Variadic,
            Mode::FuncParamOut | Mode::FuncParamTable => crate::FunctionArgumentMode::Out,
            _ => crate::FunctionArgumentMode::In,
        };
        let is_output = matches!(mode, Mode::FuncParamOut | Mode::FuncParamTable);
        // Postgres rejects defaults for output parameters, input parameters without a default
        // after one with a default, and for procedures also output parameters after one with a
        // default (`interpret_function_parameter_list`):
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L183
        if parameter.defexpr.is_some() && is_output
            || parameter.defexpr.is_none() && (!is_output || n.is_procedure) && defaults > 0
        {
            return;
        }
        let argument = crate::FunctionArgument {
            name: (!parameter.name.is_empty()).then(|| parameter.name.clone()),
            ty: argument_type,
            mode: argument_mode,
        };
        // `CALL` passes the output arguments of procedures too. Functions keep theirs apart.
        if is_output && !(n.is_procedure && mode == Mode::FuncParamOut) {
            output_arguments.push((position, argument));
            continue;
        }
        arguments.push(argument);
        inputs += 1;
        variadic |= mode == Mode::FuncParamVariadic;
        if parameter.defexpr.is_some() {
            defaults += 1;
        }
    }

    let output_types: Vec<Option<crate::typing::TypeId>> = outputs
        .iter()
        .map(|output| match &output.ty {
            Some(crate::typing::Type::Named(ty)) => Some(ty.clone()),
            _ => None,
        })
        .collect();
    let return_type = n.return_type.as_ref();
    let returns_set = return_type.is_some_and(|return_type| return_type.setof);
    let has_outputs = !outputs.is_empty();
    let return_columns = if !has_outputs {
        return_type
            .and_then(QualifiedName::of_type_name)
            .and_then(|name| c.type_(name.schema, name.name, search_path).found())
            .and_then(|type_info| type_info.attributes.clone())
    } else {
        Some(outputs)
    };

    let kind = if n.is_procedure {
        FunctionKind::Procedure
    } else {
        FunctionKind::Function
    };
    let mut function = function_info(
        &schema,
        &name,
        kind,
        inputs - defaults,
        (!variadic).then_some(inputs),
    );
    function.returns_set = returns_set;
    function.return_columns = return_columns;
    // Functions are volatile unless they say otherwise (`CreateFunction`):
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L1083
    function.volatility = Some(Behavior::of_options(&n.options).unwrap_or(Behavior::Volatile));
    let return_type = if n.is_procedure {
        // Procedures return `record` with output parameters and `void` without (`CreateFunction`):
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L1188
        let name = if has_outputs { "record" } else { "void" };
        c.type_(Some("pg_catalog"), name, search_path)
            .found()
            .and_then(|type_info| type_info.id.clone())
    } else if !has_outputs {
        n.return_type
            .as_ref()
            .and_then(|ty| crate::typing::normalize_type_name(c, ty, search_path).0)
    } else {
        None
    };
    // Postgres rejects polymorphic results that the inputs can't determine (`ProcedureCreate`):
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L98
    let inputs: Vec<Option<TypeId>> = arguments
        .iter()
        .map(|argument| argument.ty.clone())
        .collect();
    let results = std::iter::once(return_type.as_ref())
        .chain(output_types.iter().map(Option::as_ref))
        .flatten();
    for result in results {
        if is_valid_polymorphic_signature(c, result, &inputs) == Decision::Known(false) {
            return;
        }
    }
    let variadic_type = n
        .parameters
        .iter()
        .find_map(|parameter| match parameter.node.as_ref() {
            Some(NodeEnum::FunctionParameter(parameter))
                if parameter.mode() == Mode::FuncParamVariadic =>
            {
                Some(parameter.arg_type.as_ref())
            }
            _ => None,
        });
    let variadic_element = match variadic_type {
        None => Some(None),
        Some(ty) => ty
            .and_then(|ty| crate::typing::normalize_type_name(c, ty, search_path).0)
            .and_then(|id| variadic_element(c, &id))
            .map(Some),
    };
    // A variadic function whose element type is unknown can't be matched.
    function.signature = variadic_element.map(|variadic_element| crate::FunctionSignature {
        arguments,
        output_arguments,
        input_defaults: defaults,
        variadic_element,
        return_type,
        returns_set,
    });
    c.add_function(function);
}

impl Catalog {
    /// Whether the function `name` of the kind `kind`, with the input argument types `inputs`, is
    /// the one that `create` creates, both looked up with `search_path`, like a later
    /// `ALTER FUNCTION` or `CREATE OR REPLACE FUNCTION` finds it ([`LookupFuncWithArgs`]): of
    /// that kind (see [`ObjectType::finds_routine`]; `CREATE OR REPLACE` can't change it either,
    /// [`ProcedureCreate`]), the same schema and name, and the same input types, like `int` and
    /// `integer`. `function` is the name the function has by then: that of `create`, or the one
    /// a `RENAME TO` or `SET SCHEMA` gave it. `inputs` is `None` for a statement that doesn't list
    /// them, like `ALTER FUNCTION f`, which Postgres only accepts if the name is unique. An
    /// unqualified name is taken to be in the schema that `create` creates in, and a type the
    /// catalog doesn't know only matches a type with the same name.
    ///
    /// [`LookupFuncWithArgs`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L2259
    /// [`ProcedureCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L412
    pub fn is_function_of<'t>(
        &self,
        create: &CreateFunctionStmt,
        function: QualifiedName,
        kind: ObjectType,
        name: &[Node],
        inputs: Option<impl Iterator<Item = &'t TypeName> + Clone>,
        search_path: &[String],
    ) -> bool {
        let Some(named) = QualifiedName::of(name) else {
            return false;
        };
        if !kind.finds_routine(create.is_procedure) {
            return false;
        }
        if function.name != named.name
            || self.creation_schema(function.schema, search_path)
                != self.creation_schema(named.schema, search_path)
        {
            return false;
        }
        let Some(inputs) = inputs else {
            return true;
        };
        let normalize = |ty: &TypeName| crate::typing::normalize_type_name(self, ty, search_path).0;
        create.input_types().count() == inputs.clone().count()
            && create.input_types().zip(inputs).all(|(created, named)| {
                match (normalize(created), normalize(named)) {
                    (Some(created), Some(named)) => created == named,
                    _ => {
                        !created.pct_type
                            && !named.pct_type
                            && created.array_bounds.len() == named.array_bounds.len()
                            && NameParts::of(&created.names)
                                .is_some_and(|created| NameParts::of(&named.names) == Some(created))
                    }
                }
            })
    }

    /// Whether `drop`, a `DROP SCHEMA ... CASCADE`, drops the schema of the function named
    /// `function` by then, and the function with it, see [`DropStmt::cascaded_schemas`]. An
    /// unqualified name is in the schema it was created in, like in [`Self::is_function_of`].
    pub fn drops_schema_of(
        &self,
        function: QualifiedName,
        drop: &DropStmt,
        search_path: &[String],
    ) -> bool {
        let schema = self.creation_schema(function.schema, search_path);
        drop.cascaded_schemas().any(|dropped| dropped == schema)
    }
}

/// The element type of a variadic parameter. Port of the `provariadic` logic in
/// [`interpret_function_parameter_list`].
///
/// [`interpret_function_parameter_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L183
fn variadic_element(c: &Catalog, id: &crate::typing::TypeId) -> Option<crate::typing::TypeId> {
    let info = c.type_by_id(id).found()?;
    let element = match Polymorphic::from_type(&info) {
        Some(Polymorphic::AnyArray) => Polymorphic::AnyElement,
        Some(Polymorphic::AnyCompatibleArray) => Polymorphic::AnyCompatible,
        Some(Polymorphic::Any) => Polymorphic::Any,
        _ => return info.element.clone(),
    };
    element.type_id(c)
}
