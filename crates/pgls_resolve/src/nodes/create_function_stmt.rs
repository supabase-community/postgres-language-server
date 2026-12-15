//! Checks the final statement of a SQL function against its declared result, like Postgres does
//! when it creates the function (`42P13`), in [`check_sql_fn_retval`].
//!
//! [`check_sql_fn_retval`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L2116

use pgls_query::QualifiedName;
use pgls_query::{
    NodeEnum,
    protobuf::{CreateFunctionStmt, FunctionParameter, FunctionParameterMode as Mode, TypeName},
};
use pgls_query_ext::function_body::Language;

use super::{Resolver, resolve_node_enum};
use crate::{FindingKind, FunctionContext, FunctionParam, ReturnMismatch};
use pgls_catalog::typing::{
    CoercionContext, Decision, Polymorphic, Type, TypeId, can_coerce, format_type_with_search_path,
    lookup_rowtype_domain, normalize_type_name, resolve_unknown_outputs,
};
use pgls_catalog::{Behavior, Catalog, ColumnInfo, Lookup, TypeKind};

/// The pseudo-types besides [`Polymorphic`] ones. Functions returning a pseudo-type have no
/// fixed shape, and polymorphic arguments make Postgres skip the check of the body.
const OTHER_PSEUDO_TYPES: &[&str] = &[
    "cstring",
    "event_trigger",
    "fdw_handler",
    "index_am_handler",
    "internal",
    "language_handler",
    "opaque",
    "record",
    "table_am_handler",
    "trigger",
    "tsm_handler",
    "unknown",
];

/// The result a function is declared to return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredResult {
    Void,
    Value {
        /// The type as shown in messages.
        label: String,
        /// The number of columns the final statement must return, if known.
        shape: Option<ResultShape>,
        /// Where to report a mismatch.
        location: i32,
    },
}

/// The columns of a function's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultShape {
    /// Exactly one column of this type.
    Scalar(Option<TypeId>),
    /// One column per attribute, or a single column holding the whole row of type `row`.
    Row {
        row: Option<TypeId>,
        attributes: Vec<Option<TypeId>>,
    },
}

impl DeclaredResult {
    /// The result that the function `n` creates is declared to return: by its `OUT` and
    /// `TABLE` parameters, or else its return type. Each row of a `SETOF` function has the
    /// shape. `None` if the types can't be read.
    pub fn of(n: &CreateFunctionStmt, catalog: &Catalog, search_path: &[String]) -> Option<Self> {
        let params: Vec<&FunctionParameter> = n
            .parameters
            .iter()
            .map(|param| match &param.node {
                Some(NodeEnum::FunctionParameter(param)) => Some(param.as_ref()),
                _ => None,
            })
            .collect::<Option<_>>()?;
        let r = Resolver::new(catalog, search_path, None, None);
        declared_result(&r, n, &params)
    }
}

impl ResultShape {
    /// One column per attribute of `row`, a composite type.
    fn row(row: Option<TypeId>, attributes: &[ColumnInfo]) -> Self {
        ResultShape::Row {
            row,
            attributes: attributes
                .iter()
                .map(|attribute| match &attribute.ty {
                    Some(Type::Named(ty)) => Some(ty.clone()),
                    _ => None,
                })
                .collect(),
        }
    }

    /// The shape of the result of a PL/pgSQL function declared to return this one. PL/pgSQL
    /// returns a domain over a composite type as a row of the type's columns, like the type
    /// itself ([`plpgsql_exec_function`] through [`lookup_rowtype_domain`]), where a SQL function
    /// returns it as a single column.
    ///
    /// Cost: a type lookup for a scalar result, and one per domain.
    ///
    /// [`plpgsql_exec_function`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L644
    pub fn in_plpgsql(self, catalog: &Catalog) -> Self {
        let ResultShape::Scalar(Some(id)) = &self else {
            return self;
        };
        let base = catalog
            .type_by_id(id)
            .found()
            .filter(|info| info.kind == Some(TypeKind::Domain))
            .and_then(|info| lookup_rowtype_domain(catalog, info));
        match base {
            Some(base) if base.kind == Some(TypeKind::Composite) => match &base.attributes {
                Some(attributes) => ResultShape::row(Some(id.clone()), attributes),
                None => self,
            },
            _ => self,
        }
    }

    /// How the columns of a row that a PL/pgSQL function returns differ from the declared ones,
    /// if they certainly do. PL/pgSQL matches them by position, and each type must be the
    /// declared one, not one that converts to it ([`build_attrmap_by_position`]). A scalar
    /// result is a row of one column.
    ///
    /// [`build_attrmap_by_position`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/common/attmap.c#L75
    pub fn row_mismatch(&self, found: &[Option<Type>]) -> Option<ReturnMismatch> {
        let expected = match self {
            ResultShape::Scalar(ty) => std::slice::from_ref(ty),
            ResultShape::Row { attributes, .. } => attributes.as_slice(),
        };
        if expected.len() != found.len() {
            return Some(ReturnMismatch::ColumnCount {
                expected: expected.len(),
                found: found.len(),
            });
        }
        expected
            .iter()
            .zip(found)
            .enumerate()
            .find_map(|(position, (expected, found))| {
                let (Some(expected), Some(found @ Type::Named(id))) = (expected, found) else {
                    return None;
                };
                (expected != id).then(|| ReturnMismatch::ColumnType {
                    position: Some(position + 1),
                    expected: Type::Named(expected.clone()),
                    found: found.clone(),
                })
            })
    }
}

pub(super) fn resolve_create_function_stmt(r: &mut Resolver, n: &CreateFunctionStmt) {
    if n.is_procedure || Language::of(n) != Some(Language::Sql) {
        return;
    }
    let params: Vec<&FunctionParameter> = n
        .parameters
        .iter()
        .filter_map(|param| match &param.node {
            Some(NodeEnum::FunctionParameter(param)) => Some(param.as_ref()),
            _ => None,
        })
        .collect();
    // Postgres can't check the body of functions with polymorphic arguments.
    if params
        .iter()
        .any(|param| param.arg_type.as_ref().is_none_or(is_pseudo_type))
    {
        return;
    }
    let Some(DeclaredResult::Value {
        label,
        shape,
        location,
    }) = declared_result(r, n, &params)
    else {
        return;
    };
    let Some(statements) = body_statements(n) else {
        return;
    };
    let Some(last) = statements.last() else {
        return;
    };

    let returns_rows = match last {
        // `SELECT ... INTO` is rejected for other reasons.
        NodeEnum::SelectStmt(select) if select.into_clause_of_query().is_some() => return,
        // The type of a `RETURN` expression is not checked.
        NodeEnum::ReturnStmt(_) => return,
        NodeEnum::SelectStmt(_) => true,
        NodeEnum::InsertStmt(insert) => insert.returning_clause.is_some(),
        NodeEnum::UpdateStmt(update) => update.returning_clause.is_some(),
        NodeEnum::DeleteStmt(delete) => delete.returning_clause.is_some(),
        NodeEnum::MergeStmt(merge) => merge.returning_clause.is_some(),
        _ => false,
    };
    if !returns_rows {
        r.report(
            FindingKind::FunctionReturnMismatch {
                declared: label,
                mismatch: ReturnMismatch::NoRows,
            },
            location,
        );
        return;
    }

    let Some(shape) = shape else {
        return;
    };
    let Some(found) = output_columns(r, n, last) else {
        return;
    };
    if let Some(mismatch) = compare(r, &shape, &found) {
        r.report(
            FindingKind::FunctionReturnMismatch {
                declared: label,
                mismatch,
            },
            location,
        );
    }
}

/// How the final statement's columns differ from the declared result. Port of
/// [`check_sql_stmt_retval`] (through [`check_sql_fn_retval`], which only looks at the last
/// statement since Postgres 18) and [`coerce_fn_result_column`]: each column must be assignable
/// to its declared type.
///
/// [`check_sql_stmt_retval`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L2150
/// [`check_sql_fn_retval`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L2116
/// [`coerce_fn_result_column`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L2520
fn compare(r: &Resolver, shape: &ResultShape, found: &[Option<Type>]) -> Option<ReturnMismatch> {
    // `None` if it is unknown whether the column can be assigned.
    let assignable = |found: &Option<Type>, expected: &Option<TypeId>| -> Option<bool> {
        let (found, expected) = (found.as_ref()?, expected.as_ref()?);
        match can_coerce(r.catalog, found, expected, CoercionContext::Assignment) {
            Decision::Known(assignable) => Some(assignable),
            Decision::Unknown => None,
        }
    };
    let column_type = |position: Option<usize>, expected: &Option<TypeId>, found: &Option<Type>| {
        Some(ReturnMismatch::ColumnType {
            position,
            expected: Type::Named(expected.clone()?),
            found: found.clone()?,
        })
    };
    match shape {
        ResultShape::Scalar(expected) => match found {
            [found] => match assignable(found, expected)? {
                true => None,
                false => column_type(None, expected, found),
            },
            _ => Some(ReturnMismatch::ColumnCount {
                expected: 1,
                found: found.len(),
            }),
        },
        ResultShape::Row { row, attributes } => {
            // A single column may hold the whole row.
            if let [single] = found {
                match assignable(single, row)? {
                    true => return None,
                    false if attributes.len() != 1 => {
                        return Some(ReturnMismatch::ColumnCount {
                            expected: attributes.len(),
                            found: 1,
                        });
                    }
                    false => {}
                }
            }
            if found.len() != attributes.len() {
                return Some(ReturnMismatch::ColumnCount {
                    expected: attributes.len(),
                    found: found.len(),
                });
            }
            for (position, (expected, found)) in attributes.iter().zip(found).enumerate() {
                match assignable(found, expected) {
                    Some(true) => {}
                    Some(false) => return column_type(Some(position + 1), expected, found),
                    None => return None,
                }
            }
            None
        }
    }
}

impl FunctionContext {
    /// The function `n` creates, with the parameters its body sees: the input parameters, by
    /// name and as `$n` ([`get_func_input_arg_names`] in [`prepare_sql_fn_parse_info`]). `OUT`
    /// and `RETURNS TABLE` columns only describe the result, so they are not in scope and don't
    /// count for `$n`: `$1` in `f(OUT x int, a text)` is `a`. `INOUT` and `VARIADIC` parameters
    /// are inputs. `None` if a parameter can't be read.
    ///
    /// [`get_func_input_arg_names`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/fmgr/funcapi.c#L1522
    /// [`prepare_sql_fn_parse_info`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L251
    pub fn from_create_function(n: &CreateFunctionStmt) -> Option<Self> {
        let mut params = Vec::new();
        for param in &n.parameters {
            let Some(NodeEnum::FunctionParameter(param)) = &param.node else {
                return None;
            };
            if matches!(param.mode(), Mode::FuncParamOut | Mode::FuncParamTable) {
                continue;
            }
            params.push(FunctionParam::of(param)?);
        }
        Some(FunctionContext {
            function_name: QualifiedName::of(&n.funcname)?.name.to_owned(),
            params,
            plpgsql: None,
            volatility: Self::volatility_of(n),
        })
    }

    /// The index in [`Self::params`] of the parameter named `name`.
    pub(crate) fn param_index(&self, name: &str) -> Option<usize> {
        self.params
            .iter()
            .position(|param| param.name.as_deref() == Some(name))
    }

    /// The volatility that `n` declares, `VOLATILE` if it declares none ([`CreateFunction`]).
    /// `None` for a procedure.
    ///
    /// [`CreateFunction`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L1083
    pub(crate) fn volatility_of(n: &CreateFunctionStmt) -> Option<Behavior> {
        (!n.is_procedure).then(|| Behavior::of_options(&n.options).unwrap_or(Behavior::Volatile))
    }
}

impl FunctionParam {
    /// The parameter `param` declares, with its type as written. `None` if it has no type name.
    pub(crate) fn of(param: &FunctionParameter) -> Option<Self> {
        let type_name = param.arg_type.as_ref()?;
        let type_ = QualifiedName::of(&type_name.names)?;
        Some(FunctionParam {
            name: (!param.name.is_empty()).then(|| param.name.clone()),
            type_name: type_.name.to_owned(),
            type_schema: type_.schema.map(str::to_owned),
            is_array: !type_name.array_bounds.is_empty(),
            mode: param.mode(),
        })
    }
}

/// The statements of the body. `None` if it can't be read, and for `RETURN expression`
/// bodies, which always return exactly one column.
fn body_statements(n: &CreateFunctionStmt) -> Option<Vec<NodeEnum>> {
    if let Some(body) = &n.sql_body {
        // `BEGIN ATOMIC ... END` is a list holding the list of statements.
        let NodeEnum::List(outer) = body.node.as_ref()? else {
            return None;
        };
        let NodeEnum::List(statements) = outer.items.first()?.node.as_ref()? else {
            return None;
        };
        return statements
            .items
            .iter()
            .map(|statement| statement.node.clone())
            .collect();
    }
    let body = n.option_value("as")?;
    let parsed = pgls_query::parse(body).ok()?;
    Some(parsed.stmts().into_iter().cloned().collect())
}

fn declared_result(
    r: &Resolver,
    n: &CreateFunctionStmt,
    params: &[&FunctionParameter],
) -> Option<DeclaredResult> {
    let outputs: Vec<&TypeName> = params
        .iter()
        .filter(|param| {
            matches!(
                param.mode(),
                Mode::FuncParamOut | Mode::FuncParamInout | Mode::FuncParamTable
            )
        })
        .filter_map(|param| param.arg_type.as_ref())
        .collect();
    match outputs.as_slice() {
        // Without output parameters, the return type decides.
        [] => declared_type(r, n.return_type.as_ref()?),
        // A single output parameter is the result.
        [output] => declared_type(r, output),
        [first, ..] => Some(DeclaredResult::Value {
            label: "record".into(),
            shape: Some(ResultShape::Row {
                row: r.catalog.builtin_type("record"),
                attributes: outputs
                    .iter()
                    .map(|output| normalize_type_name(r.catalog, output, r.search_path).0)
                    .collect(),
            }),
            location: first.location,
        }),
    }
}

fn declared_type(r: &Resolver, type_name: &TypeName) -> Option<DeclaredResult> {
    let QualifiedName { schema, name, .. } = QualifiedName::of(&type_name.names)?;
    let is_array = !type_name.array_bounds.is_empty();
    let builtin = schema.is_none_or(|schema| schema == "pg_catalog");
    let mut label = match schema {
        Some(schema) if schema != "pg_catalog" => format!("{schema}.{name}"),
        _ => name.to_owned(),
    };
    // The type of `table.column%TYPE` is not resolved.
    if type_name.pct_type {
        return None;
    }
    if is_array {
        label.push_str("[]");
    }
    if builtin && !is_array && name == "void" {
        return Some(DeclaredResult::Void);
    }
    if builtin && !is_array && is_pseudo_type_name(name) {
        return Some(DeclaredResult::Value {
            label,
            shape: None,
            location: type_name.location,
        });
    }

    // A missing type is reported by the `unknownType` rule.
    let Lookup::Found(type_info) = r.catalog.type_(schema, name, r.search_path) else {
        return None;
    };
    let (id, _) = normalize_type_name(r.catalog, type_name, r.search_path);
    if let Some(id) = &id {
        label = format_type_with_search_path(r.catalog, &Type::Named(id.clone()), r.search_path)
            .unwrap_or(label);
    }
    let shape = if is_array {
        Some(ResultShape::Scalar(id))
    } else {
        match type_info.kind {
            // Postgres treats domains as scalars, even over composite types.
            Some(TypeKind::Composite) => type_info
                .attributes
                .as_ref()
                .map(|attributes| ResultShape::row(id, attributes)),
            Some(
                TypeKind::Base
                | TypeKind::Domain
                | TypeKind::Enum
                | TypeKind::Range
                | TypeKind::Multirange,
            ) => Some(ResultShape::Scalar(id)),
            Some(TypeKind::Pseudo) => None,
            // Without metadata, attributes mean a composite type.
            None if type_info.attributes.is_some() => {
                type_info
                    .attributes
                    .as_ref()
                    .map(|attributes| ResultShape::Row {
                        row: id,
                        attributes: vec![None; attributes.len()],
                    })
            }
            None if type_info.schema == "pg_catalog" => Some(ResultShape::Scalar(id)),
            None => None,
        }
    };
    Some(DeclaredResult::Value {
        label,
        shape,
        location: type_name.location,
    })
}

fn is_pseudo_type(type_name: &TypeName) -> bool {
    let Some(QualifiedName { schema, name, .. }) = QualifiedName::of(&type_name.names) else {
        return true;
    };
    schema.is_none_or(|schema| schema == "pg_catalog") && is_pseudo_type_name(name)
}

fn is_pseudo_type_name(name: &str) -> bool {
    Polymorphic::from_name(name).is_some() || OTHER_PSEUDO_TYPES.contains(&name)
}

/// The types of the columns the final statement returns, if the columns are known with
/// certainty. Unknown literals are `text`: Postgres resolves them before checking the result.
fn output_columns(
    r: &Resolver,
    n: &CreateFunctionStmt,
    last: &NodeEnum,
) -> Option<Vec<Option<Type>>> {
    let function = FunctionContext::from_create_function(n)?;
    // The body is resolved on its own, and its findings are reported for its statements.
    let mut body = Resolver::new(r.catalog, r.search_path, Some(&function), None);
    let output = resolve_node_enum(&mut body, last)?;
    let columns = output.names()?;
    if body.has_findings() {
        return None;
    }
    match output.columns() {
        Some(output) if output.len() == columns.len() => Some(
            resolve_unknown_outputs(r.catalog, Some(output))?
                .into_iter()
                .map(|column| column.ty)
                .collect(),
        ),
        _ => Some(vec![None; columns.len()]),
    }
}
