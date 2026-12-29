//! The types of PL/pgSQL functions that libpg_query can't compile without a catalog, see
//! [`TypeName::needs_catalog`](crate::protobuf::TypeName::needs_catalog), and the variables of
//! unknown type that it compiles instead.

use std::collections::HashSet;

use pgls_text_size::TextRange;

use crate::NodeEnum;
use crate::protobuf::{
    FunctionParameterMode, PLpgSqlFunction, PLpgSqlType, PLpgSqlTypeType,
    p_lpg_sql_datum::Node as Datum,
};

/// The type that replaces one libpg_query can't compile in a declaration of the body. PL/pgSQL
/// compiles `word%TYPE` without looking `word` up ([`plpgsql_parse_wordtype`]), to a variable of
/// unknown type: its type has no OID and the name `word%TYPE`.
///
/// [`plpgsql_parse_wordtype`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_pl_plpgsql_src_pl_comp.c#L1268
const UNKNOWN_TYPE_WORD: &str = "pgls_unknown_type";

/// The name libpg_query gives the type of a variable declared with [`UNKNOWN_TYPE_WORD`].
const UNKNOWN_TYPE_NAME: &str = "pgls_unknown_type%TYPE";

/// What [`Self::replace`] replaced in a `CREATE FUNCTION` or `DO` statement, each with the type
/// as written.
#[derive(Debug, Default)]
pub struct UnknownTypes {
    /// The parameters whose type is replaced with `text`, by index and name.
    parameters: Vec<(usize, String, String)>,
    /// The parameters whose type is replaced with `record`, by index and name.
    row_parameters: Vec<(usize, String)>,
    /// Whether the result type is replaced with `text`.
    result: bool,
    /// The declarations of the body whose type is replaced with `pgls_unknown_type%TYPE`, in
    /// order.
    declarations: Vec<String>,
    /// How many declarations of the body have their type replaced with `record`.
    row_declarations: usize,
    /// Whether a `VARIADIC` parameter is made an `IN` one.
    variadic: bool,
}

impl UnknownTypes {
    /// Replaces, in a PL/pgSQL `CREATE FUNCTION` or `DO` statement, the types that libpg_query
    /// can't compile without a catalog with ones it compiles the body the same with:
    ///
    /// - the type of a parameter, and the result type, with `text`, whose variable is a scalar
    ///   like that of any type but a composite one;
    /// - `declared_types`, the types of declarations of the body that libpg_query can't compile,
    ///   in order, each by its range in the body, with the type as written and whether the body
    ///   assigns a field of the variable, with `pgls_unknown_type%TYPE`, a scalar variable of
    ///   unknown type, like libpg_query's `%TYPE` and `%ROWTYPE` variables;
    /// - the type of a parameter, or of a declaration, that isn't an array and whose fields the
    ///   body assigns, `row_parameters` by name, with `record` instead: PL/pgSQL finds a field,
    ///   like `u.id` in `u.id := 1`, of a record only ([`plpgsql_parse_dblword`]), and Postgres
    ///   compiles a variable of a composite type as a record of that type
    ///   ([`plpgsql_build_variable`]), so its fields are those of the type as written;
    /// - and `VARIADIC` with `IN`, since libpg_query finds no element type for any array.
    ///   PL/pgSQL compiles a `VARIADIC` parameter like an `IN` one ([`plpgsql_compile_callback`]).
    ///
    /// A replaced type takes the line breaks of the replaced text with it, so that every line of
    /// the body stays where it was.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L352-L355
    /// [`plpgsql_parse_dblword`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1385-L1407
    /// [`plpgsql_build_variable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1780-L1789
    pub fn replace(
        stmt: &mut NodeEnum,
        declared_types: impl IntoIterator<Item = (TextRange, String, bool)>,
        row_parameters: &HashSet<String>,
    ) -> Self {
        let mut replaced = Self::default();
        let language = match stmt {
            NodeEnum::CreateFunctionStmt(create_fn) => create_fn.option_value("language"),
            NodeEnum::DoStmt(stmt) => stmt.option_value("language"),
            _ => return replaced,
        };
        // libpg_query compiles PL/pgSQL only, the default language.
        if language.is_some_and(|language| language != "plpgsql") {
            return replaced;
        }
        if let NodeEnum::CreateFunctionStmt(create_fn) = stmt {
            for (index, parameter) in create_fn.parameters.iter_mut().enumerate() {
                let Some(NodeEnum::FunctionParameter(parameter)) = parameter.node.as_mut() else {
                    continue;
                };
                if parameter.mode() == FunctionParameterMode::FuncParamVariadic {
                    parameter.set_mode(FunctionParameterMode::FuncParamIn);
                    replaced.variadic = true;
                }
                let Some(arg_type) = parameter.arg_type.as_mut() else {
                    continue;
                };
                if row_parameters.contains(&parameter.name) && arg_type.array_bounds.is_empty() {
                    if arg_type.replace_with("record").is_some() {
                        replaced
                            .row_parameters
                            .push((index, parameter.name.clone()));
                    }
                } else if let Some(written) = arg_type.replace_with("text") {
                    replaced
                        .parameters
                        .push((index, parameter.name.clone(), written));
                }
            }
            replaced.result = create_fn
                .return_type
                .as_mut()
                .and_then(|return_type| return_type.replace_with("text"))
                .is_some();
        }
        let mut declared_types = declared_types.into_iter().peekable();
        if let Some(body) = stmt.string_body_mut()
            && declared_types.peek().is_some()
        {
            let mut replaced_body = String::with_capacity(body.len());
            let mut end = 0;
            for (range, written, row) in declared_types {
                let range = std::ops::Range::<usize>::from(range);
                let (Some(before), Some(text)) =
                    (body.get(end..range.start), body.get(range.clone()))
                else {
                    continue;
                };
                replaced_body.push_str(before);
                if row {
                    replaced_body.push_str("record ");
                    replaced.row_declarations += 1;
                } else {
                    replaced_body.push_str(UNKNOWN_TYPE_WORD);
                    replaced_body.push_str("%type ");
                    replaced.declarations.push(written);
                }
                replaced_body.extend(text.matches('\n'));
                end = range.end;
            }
            replaced_body.push_str(body.get(end..).unwrap_or_default());
            *body = replaced_body;
        }
        replaced
    }

    pub fn is_empty(&self) -> bool {
        self.parameters.is_empty()
            && self.row_parameters.is_empty()
            && !self.result
            && self.declarations.is_empty()
            && self.row_declarations == 0
            && !self.variadic
    }

    /// Gives the variables whose type [`Self::replace`] replaced with an unknown one the type as
    /// written, without an OID, like libpg_query's `%TYPE` variables, and the function no result
    /// type (OID 0). Those replaced with `record` stay records of unknown type, like those of a
    /// type in `public` that libpg_query doesn't know. `false` if `function` doesn't have the
    /// variables of the replaced types, so that something else than a declaration was replaced.
    pub fn restore(&self, function: &mut PLpgSqlFunction) -> bool {
        let unknown = |written: &str| PLpgSqlType {
            typname: written.to_owned(),
            ttype: PLpgSqlTypeType::PlpgsqlTtypeScalar.into(),
            ..PLpgSqlType::default()
        };
        // An unnamed parameter is `$n`.
        let is_parameter = |refname: &str, index: usize, name: &str| {
            refname == name || refname == format!("${}", index + 1)
        };
        for (index, name, written) in &self.parameters {
            let Some(Datum::Var(var)) = function
                .datums
                .get_mut(*index)
                .and_then(|datum| datum.node.as_mut())
            else {
                return false;
            };
            if !is_parameter(&var.refname, *index, name) {
                return false;
            }
            var.datatype = Some(unknown(written));
        }
        for (index, name) in &self.row_parameters {
            let Some(Datum::Rec(rec)) = function
                .datums
                .get(*index)
                .and_then(|datum| datum.node.as_ref())
            else {
                return false;
            };
            if !is_parameter(&rec.refname, *index, name) {
                return false;
            }
        }
        if self.result {
            function.fn_rettype = 0;
        }
        let mut declarations = self.declarations.iter();
        for datum in &mut function.datums {
            if let Some(Datum::Var(var)) = datum.node.as_mut()
                && var
                    .datatype
                    .as_ref()
                    .is_some_and(|datatype| datatype.typname == UNKNOWN_TYPE_NAME)
            {
                let Some(written) = declarations.next() else {
                    return false;
                };
                var.datatype = Some(unknown(written));
            }
        }
        declarations.next().is_none()
    }
}
