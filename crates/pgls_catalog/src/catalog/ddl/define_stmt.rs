use pgls_query::NodeEnum;
use pgls_query::QualifiedName;
use pgls_query::protobuf::{DefElem, DefineStmt, Node, ObjectType};

use crate::catalog::Catalog;
use crate::catalog::overlay::{OtherOperator, function_info};
use crate::lookup::FunctionKind;
use crate::typing::{TypeId, normalize_type_name};
use crate::{OperatorInfo, OperatorKind, TypeKind};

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
        ObjectType::ObjectType => define_base_type(c, name, &n.definition, search_path),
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

/// Adds the base type of `CREATE TYPE name (...)`, or the shell type of `CREATE TYPE name`, which is
/// a pseudo-type until the base type fills it in ([`TypeShellMake`]).
///
/// [`TypeShellMake`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_type.c#L57
fn define_base_type(
    c: &mut Catalog,
    name: QualifiedName,
    definition: &[Node],
    search_path: &[String],
) {
    let (schema, name) = c.creation_key(name, search_path);
    let (kind, category) = if definition.is_empty() {
        (TypeKind::Pseudo, 'P')
    } else {
        // Without the option, `TYPCATEGORY_USER`.
        let category = DefElem::find(definition, "category")
            .and_then(|category| category.string_value()?.chars().next());
        (TypeKind::Base, category.unwrap_or('U'))
    };
    c.define_type_with_metadata(schema, name, None, kind, category, None);
}

/// Adds the operator with its argument types, and the result type and volatility of its
/// function, like [`OperatorCreate`]: after the shell operators it makes for a commutator or
/// negator that doesn't exist. The operators are incomplete if we can't tell what the operator
/// is, or whether its commutator or negator exists.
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
    let Some(right) = operator.right.clone() else {
        return;
    };
    let left = operator.left.clone();
    let commutator = DefElem::find(definition, "commutator").map(DefElem::qualified_name);
    let negator = DefElem::find(definition, "negator").map(DefElem::qualified_name);
    // Postgres rejects a commutator of a prefix operator and a negator of an operator that
    // doesn't return a boolean (`OperatorValidateParams`), and an operator that exists, unless
    // it is a shell.
    let returns_boolean = c
        .builtin_type("bool")
        .is_none_or(|boolean| operator.result.as_ref() == Some(&boolean));
    if commutator.is_some() && left.is_none()
        || negator.is_some() && !returns_boolean
        || c.existing_operator(&operator)
            .is_some_and(|existing| existing.result.is_some())
    {
        return;
    }
    let mut commutator_shell = None;
    if let (Some(commutator), Some(left)) = (commutator, &left) {
        // The commutator has the argument types swapped.
        let other = c.other_operator(
            commutator,
            Some(right.clone()),
            left.clone(),
            &operator,
            search_path,
        );
        if let OtherOperator::Shell(shell) = other {
            commutator_shell = Some(shell);
        }
    }
    if let Some(negator) = negator {
        let itself = match c.other_operator(negator, left, right, &operator, search_path) {
            OtherOperator::Existing(other) => other.is_same_operator(&operator),
            OtherOperator::Itself => true,
            OtherOperator::Shell(_) | OtherOperator::Unknown => false,
        };
        // Postgres rejects an operator that is its own negator, so the commutator's shell is
        // gone too.
        if itself {
            if let Some(shell) = commutator_shell {
                c.remove_operator(&shell);
            }
            return;
        }
    }
    c.add_operator(operator);
}

/// The operator that `CREATE OPERATOR` creates, like [`DefineOperator`]. Its function is the one
/// with exactly its argument types, like [`LookupFuncName`]. `None` if we don't know the types,
/// the function or its result type, or Postgres rejects the statement.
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
    // Only a shell has no result type.
    let result = function.signature.as_ref()?.return_type.clone()?;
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
        result: Some(result),
        volatility: function.volatility,
        left,
        right: Some(right),
    })
}
