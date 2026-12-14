use pgls_query::NodeEnum;
use pgls_query::QualifiedName;
use pgls_query::protobuf::{DefElem, DefineStmt, Node, ObjectType};

use crate::catalog::{Catalog, overlay::function_info};
use crate::lookup::FunctionKind;
use crate::typing::{TypeId, normalize_type_name};
use crate::{OperatorInfo, OperatorKind};

/// `CREATE AGGREGATE`, `CREATE OPERATOR`, `CREATE TYPE name (...)` and shell types. Models
/// [`DefineType`] and [`DefineOperator`].
///
/// [`DefineType`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/typecmds.c#L153
/// [`DefineOperator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/operatorcmds.c#L67
pub(super) fn apply_define_stmt(c: &mut Catalog, n: &DefineStmt, search_path: &[String]) {
    let Some(name) = QualifiedName::of(&n.defnames) else {
        return;
    };
    match n.kind() {
        ObjectType::ObjectType => c.define_type(name, None, search_path),
        ObjectType::ObjectOperator => define_operator(c, name, &n.definition, search_path),
        ObjectType::ObjectAggregate => {
            let (schema, name) = c.creation_key(name, search_path);
            // The arity of aggregates (ordered-set, `*`, variadic) is not modelled.
            c.add_function(function_info(
                &schema,
                &name,
                FunctionKind::Aggregate,
                0,
                None,
            ));
        }
        _ => {}
    }
}

/// Adds the operator with its argument types, and the result type and volatility of its
/// function. The operators are incomplete if we can't tell what the operator is, and if
/// [`OperatorCreate`] may create a shell operator for its commutator or negator, which we don't
/// follow.
///
/// [`OperatorCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L321
fn define_operator(
    c: &mut Catalog,
    name: QualifiedName,
    definition: &[Node],
    search_path: &[String],
) {
    let Some(operator) = operator_info(c, name, definition, search_path) else {
        c.operators_incomplete = true;
        return;
    };
    // `get_other_operator` creates no shell for an operator that is its own commutator.
    let shell = DefElem::find(definition, "negator").is_some()
        || DefElem::find(definition, "commutator").is_some_and(|commutator| {
            commutator.qualified_name().is_none_or(|commutator| {
                commutator.name != operator.name
                    || c.creation_schema(commutator.schema, search_path) != operator.schema
                    || operator.left != operator.right
            })
        });
    if shell {
        c.operators_incomplete = true;
    }
    c.add_operator(operator);
}

/// The operator that `CREATE OPERATOR` creates, like [`DefineOperator`]. Its function is the one
/// with exactly its argument types, like [`LookupFuncName`]. `None` if we don't know the types or
/// the function, or Postgres rejects the statement.
///
/// [`DefineOperator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/operatorcmds.c#L67
/// [`LookupFuncName`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L2197
fn operator_info(
    c: &Catalog,
    name: QualifiedName,
    definition: &[Node],
    search_path: &[String],
) -> Option<OperatorInfo> {
    // `None` if the argument is unknown, `Some(None)` without it.
    let argument = |option: &str| -> Option<Option<TypeId>> {
        let Some(def) = DefElem::find(definition, option) else {
            return Some(None);
        };
        match def.arg.as_deref()?.node.as_ref()? {
            NodeEnum::TypeName(type_name) if !type_name.setof => {
                normalize_type_name(c, type_name, search_path).0.map(Some)
            }
            _ => None,
        }
    };
    let left = argument("leftarg")?;
    // Postgres rejects an operator without a right argument: postfix operators are gone.
    let right = argument("rightarg")??;
    // `function` and `procedure` mean the same, and the last one wins.
    let function = definition
        .iter()
        .rev()
        .find_map(|option| match option.node.as_ref()? {
            NodeEnum::DefElem(def) if def.defname == "function" || def.defname == "procedure" => {
                def.qualified_name()
            }
            _ => None,
        })?;
    let input_types: Vec<&TypeId> = left.iter().chain([&right]).collect();
    let function = c
        .functions(function.schema, function.name, search_path)
        .found()?
        .into_iter()
        .find(|overload| {
            overload
                .signature
                .as_ref()
                .and_then(crate::FunctionSignature::input_types)
                .is_some_and(|types| types == input_types)
        })
        .filter(|function| function.kind != FunctionKind::Procedure)?;
    let (schema, name) = c.creation_key(name, search_path);
    Some(OperatorInfo {
        // Not an oid of a built-in operator.
        oid: 0,
        schema,
        name,
        kind: if left.is_some() {
            OperatorKind::Infix
        } else {
            OperatorKind::Prefix
        },
        result: function
            .signature
            .as_ref()
            .and_then(|signature| signature.return_type.clone()),
        volatility: function.volatility,
        left,
        right: Some(right),
    })
}
