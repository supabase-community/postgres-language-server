use std::ffi::{CStr, CString};
use std::sync::LazyLock;

use prost::Message;
use regex::Regex;

use crate::NodeEnum;
use crate::bindings::*;
use crate::error::*;
use crate::protobuf::Token;
use crate::protobuf::{self, PLpgSqlFunction};
use crate::unknown_types::UnknownTypes;
use crate::{Identifier, NameParts};

/// Parses the PL/pgSQL functions of the `CREATE FUNCTION`, `CREATE PROCEDURE` and `DO` statements
/// in `stmt`, one per statement, and returns libpg_query's parse trees of them. Their SQL
/// statements and expressions are kept as text, see [`protobuf::PLpgSqlExpr`].
///
/// libpg_query has no catalog. A function with a parameter, result or variable of a type it can't
/// compile without one, like `auth.users` or an array of an enum, is compiled again with
/// variables of unknown type instead, which have the type as written and no OID, like those of
/// `%TYPE`.
///
/// # Example
///
/// ```rust
/// let result = pgls_query::parse_plpgsql("
///     CREATE OR REPLACE FUNCTION cs_fmt_browser_version(v_name varchar, v_version varchar)
///     RETURNS varchar AS $$
///     BEGIN
///         IF v_version IS NULL THEN
///             RETURN v_name;
///         END IF;
///         RETURN v_name || '/' || v_version;
///     END;
///     $$ LANGUAGE plpgsql;
/// ");
/// assert!(result.is_ok());
/// assert_eq!(result.unwrap().functions().len(), 1);
/// ```
pub fn parse_plpgsql(stmt: &str) -> Result<PlpgsqlParseResult> {
    match PlpgsqlParseResult::compile(stmt) {
        Err(error) if error.is_false_positive_without_catalog(stmt) => {
            PlpgsqlParseResult::compile_with_unknown_types(stmt).ok_or(error)
        }
        result => result,
    }
}

/// The result of parsing PL/pgSQL functions, see [`parse_plpgsql`].
#[derive(Debug)]
pub struct PlpgsqlParseResult {
    /// The parsed protobuf result
    pub protobuf: protobuf::PLpgSqlParseResult,
}

impl PlpgsqlParseResult {
    pub fn new(protobuf: protobuf::PLpgSqlParseResult) -> Self {
        Self { protobuf }
    }

    /// Compiles the PL/pgSQL functions of `stmt` with libpg_query.
    fn compile(stmt: &str) -> Result<Self> {
        let input = CString::new(stmt)?;
        let result = unsafe { pg_query_parse_plpgsql_protobuf(input.as_ptr()) };
        let parse_result = if !result.error.is_null() {
            let message = unsafe { CStr::from_ptr((*result.error).message) }
                .to_string_lossy()
                .to_string();
            let context = unsafe { (*result.error).context };
            let lineno = (!context.is_null())
                .then(|| {
                    Error::plpgsql_lineno(&unsafe { CStr::from_ptr(context) }.to_string_lossy())
                })
                .flatten();
            Err(Error::Plpgsql { message, lineno })
        } else {
            let data = unsafe {
                std::slice::from_raw_parts(
                    result.parse_tree.data as *const u8,
                    result.parse_tree.len,
                )
            };
            protobuf::PLpgSqlParseResult::decode(data)
                .map_err(Error::from)
                .map(PlpgsqlParseResult::new)
        };
        unsafe { pg_query_free_plpgsql_protobuf_parse_result(result) };
        parse_result
    }

    /// Compiles the PL/pgSQL functions of `stmt` with the types that libpg_query can't compile
    /// replaced ([`UnknownTypes::replace`]), and gives their variables the types as written
    /// ([`UnknownTypes::restore`]). `None` if there is no such type, or libpg_query still fails,
    /// so that the error of the statement as written stands.
    ///
    /// Cost: a parse of `stmt`, a scan of each body and a parse of each type in it, a deparse of
    /// the `CREATE FUNCTION` and `DO` statements and their compilation.
    fn compile_with_unknown_types(stmt: &str) -> Option<Self> {
        let mut parsed = crate::parse(stmt).ok()?;
        // libpg_query compiles these, one function each, in order.
        parsed.protobuf.stmts.retain(|raw| {
            matches!(
                raw.stmt.as_ref().and_then(|stmt| stmt.node.as_ref()),
                Some(NodeEnum::CreateFunctionStmt(_) | NodeEnum::DoStmt(_))
            )
        });
        let replaced: Vec<UnknownTypes> = parsed
            .stmts_mut()
            .into_iter()
            .map(UnknownTypes::replace)
            .collect();
        if replaced.iter().all(UnknownTypes::is_empty) {
            return None;
        }
        let mut result = Self::compile(&parsed.deparse().ok()?).ok()?;
        let functions = &mut result.protobuf.functions;
        (functions.len() == replaced.len()
            && functions
                .iter_mut()
                .zip(&replaced)
                .all(|(function, replaced)| replaced.restore(function)))
        .then_some(result)
    }

    /// The parsed function, if there is exactly one.
    pub fn function(&self) -> Option<&PLpgSqlFunction> {
        match self.protobuf.functions.as_slice() {
            [function] => Some(function),
            _ => None,
        }
    }

    /// The parsed functions, one per statement of the input that has a PL/pgSQL body.
    pub fn functions(&self) -> &[PLpgSqlFunction] {
        &self.protobuf.functions
    }

    pub fn into_functions(self) -> Vec<PLpgSqlFunction> {
        self.protobuf.functions
    }
}

/// The start of the name of the variable that a `CASE` with a test expression compares its
/// `WHEN` values with, `__Case__Variable_<n>__` ([`make_case`]).
///
/// [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4122
pub const CASE_VARIABLE_PREFIX: &str = "__Case__Variable_";

/// Messages libpg_query reports on valid PL/pgSQL functions because it compiles them without a
/// catalog: it only knows the types of `pg_catalog`, reads an unknown type in `public` as
/// `record`, so an array of one as `_record`, which a variable can't have, finds no element type
/// for a `VARIADIC` array, and fails with `Not implemented` on anything else, e.g. a type in
/// another schema. Postgres writes an array of `record` as `record[]`, so a message with
/// `_record` only comes from libpg_query.
/// https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_backend_utils_cache_syscache.c#L332-L344
const NO_CATALOG_ERRORS: &[&str] = &[
    "Not implemented",
    "cannot accept type _record",
    "cannot return type _record",
    "has pseudo-type _record",
    "VARIADIC parameter must be an array",
];

/// `"v_row.id" is not a known variable`: without a catalog, libpg_query doesn't know the fields
/// of a composite type. https://github.com/pganalyze/libpg_query/issues/159
#[expect(
    clippy::unwrap_used,
    reason = "the pattern is a constant, which `recognises_composite_type_errors` compiles"
)]
static COMPOSITE_TYPE_ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\\?"([^"\\]+\.[^"\\]+)\\?" is not a known variable"#).unwrap());

/// `record variable cannot be part of multiple-item INTO list`, and `"m" is not a scalar variable`
/// for a later variable of the list or the target of `GET DIAGNOSTICS`: libpg_query reads a
/// variable of an unknown type, like an enum, as `record`. Postgres raises them for variables it
/// reads as `record` too, see [`FunctionVariables::is_record`].
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3614-L3627
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3678-L3687
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1160-L1174
const RECORD_IN_INTO_LIST_ERROR: &str = "record variable cannot be part of multiple-item INTO list";

#[expect(
    clippy::unwrap_used,
    reason = "the pattern is a constant, which `recognises_record_variables_in_a_multiple_item_into_list` compiles"
)]
static NOT_SCALAR_ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\\?"([^"\\]+)\\?" is not a scalar variable"#).unwrap());

impl Error {
    /// The line of the body in the context of an error of [`parse_plpgsql`], `compilation of
    /// PL/pgSQL function "f" near line 3` ([`plpgsql_compile_error_callback`]), counted like
    /// [`PLpgSqlStmt::lineno`]. It is the line of the statement that PL/pgSQL located last, so
    /// the error is on it or after it: PL/pgSQL locates a SQL statement only after it parsed
    /// it, and a block only at its end. libpg_query doesn't keep the position of the error in
    /// the body (`internalpos`).
    ///
    /// [`plpgsql_compile_error_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L885
    fn plpgsql_lineno(context: &str) -> Option<i32> {
        context
            .lines()
            .find(|line| line.starts_with("compilation of PL/pgSQL function "))?
            .rsplit_once(" near line ")?
            .1
            .parse()
            .ok()
    }

    /// The text of the token that the message of a syntax error says it is at or near, like
    /// `retur` of `syntax error at or near "retur"` ([`scanner_yyerror`], [`plpgsql_yyerror`]).
    ///
    /// [`scanner_yyerror`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L1222
    /// [`plpgsql_yyerror`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_scanner.c#L534
    pub fn near(&self) -> Option<&str> {
        let (Error::Parse(message) | Error::Plpgsql { message, .. }) = self else {
            return None;
        };
        message.split_once(" at or near \"")?.1.strip_suffix('"')
    }

    /// Whether [`parse_plpgsql`] reports this error on `create_function`, the text of the
    /// `CREATE FUNCTION` statement it parsed, while the function may be valid, because
    /// libpg_query compiles it without a catalog: it doesn't know the fields of a composite type
    /// or any type outside `pg_catalog`.
    ///
    /// Cost: for an error about a record variable in an `INTO` list, parsing and scanning
    /// `create_function`, see [`FunctionVariables::new`]; nothing for any other error.
    pub fn is_false_positive_without_catalog(&self, create_function: &str) -> bool {
        let Error::Plpgsql { message, .. } = self else {
            return false;
        };
        if COMPOSITE_TYPE_ERROR_RE.is_match(message)
            || NO_CATALOG_ERRORS
                .iter()
                .any(|error| message.contains(error))
        {
            return true;
        }
        let variables = || FunctionVariables::new(create_function);
        if message.contains(RECORD_IN_INTO_LIST_ERROR) {
            return !variables().is_some_and(|variables| {
                variables
                    .into_list_heads
                    .iter()
                    .any(|name| variables.is_record(name))
            });
        }
        if let Some(name) = NOT_SCALAR_ERROR_RE
            .captures(message)
            .and_then(|captures| captures.get(1))
        {
            return !variables().is_some_and(|variables| variables.is_record(name.as_str()));
        }
        false
    }
}

/// What the text of a PL/pgSQL function tells about its variables without a catalog.
struct FunctionVariables {
    /// The name of each parameter and of each variable of a `DECLARE` section, and whether its
    /// type is `record`, `pg_catalog.record` or a `%ROWTYPE`.
    declarations: Vec<(String, bool)>,
    /// The variables that start an `INTO` list of more than one variable, like `r` in
    /// `SELECT 1, 2 INTO STRICT r, x`. Qualified names, like `block.r`, are left out.
    into_list_heads: Vec<String>,
}

impl FunctionVariables {
    /// The variables of the function that `create_function`, the text of its `CREATE FUNCTION`
    /// statement, creates. `None` if it has no string body, or the body can't be scanned.
    ///
    /// Cost: parsing `create_function` and scanning its body.
    fn new(create_function: &str) -> Option<Self> {
        let NodeEnum::CreateFunctionStmt(create_fn) =
            crate::parse(create_function).ok()?.into_root()?
        else {
            return None;
        };
        let body = create_fn.option_value("as")?;
        let tokens: Vec<(Token, String)> = crate::scan(body)
            .ok()?
            .tokens
            .iter()
            .filter(|token| !matches!(token.token(), Token::SqlComment | Token::CComment))
            .map(|token| {
                let name = Identifier::new(token.text(body).unwrap_or_default()).name();
                (token.token(), name)
            })
            .collect();

        let mut declarations: Vec<(String, bool)> = create_fn
            .parameters
            .iter()
            .filter_map(|parameter| match parameter.node.as_ref()? {
                NodeEnum::FunctionParameter(parameter) => Some(parameter),
                _ => None,
            })
            .map(|parameter| {
                let is_record = parameter.arg_type.as_ref().is_some_and(|type_name| {
                    !type_name.pct_type
                        && type_name.array_bounds.is_empty()
                        && NameParts::of(&type_name.names).is_some_and(|parts| {
                            matches!(parts.as_slice(), ["record"] | ["pg_catalog", "record"])
                        })
                });
                (parameter.name.clone(), is_record)
            })
            .collect();
        // A `DECLARE` section reaches up to its `BEGIN`, a declaration up to its `;`:
        // `name [CONSTANT] type [COLLATE ...] [NOT NULL] [{ DEFAULT | := | = } ...];`
        let mut in_section = false;
        for (index, (token, _)) in tokens.iter().enumerate() {
            let start = match token {
                Token::Declare => index + 1,
                Token::Ascii59 if in_section => index + 1,
                Token::BeginP => {
                    in_section = false;
                    continue;
                }
                _ => continue,
            };
            in_section = true;
            let mut declaration = tokens.get(start..).unwrap_or_default().iter();
            let Some((kind, name)) = declaration.next() else {
                continue;
            };
            if *kind == Token::BeginP {
                continue;
            }
            let type_names: Vec<&str> = declaration
                .map(|(_, name)| name.as_str())
                .skip_while(|name| *name == "constant")
                .take_while(|name| {
                    !matches!(*name, ";" | ":=" | "=" | "default" | "not" | "collate")
                })
                .collect();
            let is_record = matches!(
                type_names.as_slice(),
                ["record"] | ["pg_catalog", ".", "record"] | [.., "%", "rowtype"]
            );
            declarations.push((name.clone(), is_record));
        }

        let into_list_heads = tokens
            .iter()
            .enumerate()
            .filter(|(_, (token, _))| *token == Token::Into)
            .filter_map(|(index, _)| {
                let mut target = tokens.get(index + 1..)?;
                if let [(Token::StrictP, _), rest @ ..] = target {
                    target = rest;
                }
                match target {
                    [(_, name), (Token::Ascii44, _), ..] => Some(name.clone()),
                    _ => None,
                }
            })
            .collect();

        Some(Self {
            declarations,
            into_list_heads,
        })
    }

    /// Whether Postgres reads the variable `name` as a record, like libpg_query reads it: it is
    /// declared, and every parameter and variable of the name is a `record` or a `%ROWTYPE`. A
    /// variable of a type like `mood` may be a scalar enum or a composite type, which only the
    /// catalog tells, and a variable of the same name in another block may be the one meant.
    fn is_record(&self, name: &str) -> bool {
        let mut declarations = self
            .declarations
            .iter()
            .filter(|(declared, _)| declared == name)
            .peekable();
        declarations.peek().is_some() && declarations.all(|(_, is_record)| *is_record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protobuf::{
        PLpgSqlDatum, PLpgSqlStmt, PLpgSqlStmtBlock, p_lpg_sql_datum::Node as Datum,
        p_lpg_sql_stmt::Node,
    };

    /// The body of the one function of `sql`.
    fn body(sql: &str) -> PLpgSqlStmtBlock {
        let function = parse_plpgsql(sql).unwrap().into_functions().remove(0);
        function.action.unwrap()
    }

    #[test]
    fn parses_a_simple_function() {
        let result = parse_plpgsql(
            "CREATE OR REPLACE FUNCTION test_func() RETURNS void AS $$
            BEGIN
                NULL;
            END;
            $$ LANGUAGE plpgsql;",
        )
        .unwrap();
        let function = result.function().unwrap();
        // `NULL;` compiles to nothing, PL/pgSQL adds a `RETURN` at the end of the body.
        let action = function.action.as_ref().unwrap();
        assert!(matches!(
            action.body.as_slice(),
            [PLpgSqlStmt {
                node: Some(Node::StmtReturn(_))
            }]
        ));
    }

    #[test]
    fn parses_assignments() {
        let body = body(
            "CREATE FUNCTION add_numbers(a int, b int) RETURNS int AS $$
            DECLARE
                result int;
            BEGIN
                result := a + b;
                RETURN result;
            END;
            $$ LANGUAGE plpgsql;",
        );
        let [assign, ret, ..] = body.body.as_slice() else {
            panic!("{body:#?}");
        };
        let Some(Node::StmtAssign(assign)) = &assign.node else {
            panic!("{assign:#?}");
        };
        // The expression of an assignment is the whole assignment.
        assert_eq!(assign.expr.as_ref().unwrap().query, "result := a + b");
        assert!(matches!(ret.node, Some(Node::StmtReturn(_))));
    }

    #[test]
    fn parses_if_conditions() {
        let body = body(
            "CREATE FUNCTION cs_fmt_browser_version(v_name varchar, v_version varchar)
            RETURNS varchar AS $$
            BEGIN
                IF v_version IS NULL THEN
                    RETURN v_name;
                END IF;
                RETURN v_name || '/' || v_version;
            END;
            $$ LANGUAGE plpgsql;",
        );
        let Some(Node::StmtIf(stmt)) = &body.body[0].node else {
            panic!("{body:#?}");
        };
        assert_eq!(stmt.cond.as_ref().unwrap().query, "v_version IS NULL");
        assert!(matches!(stmt.then_body[0].node, Some(Node::StmtReturn(_))));
        assert!(matches!(body.body[1].node, Some(Node::StmtReturn(_))));
    }

    #[test]
    fn parses_while_loops() {
        let body = body(
            "CREATE FUNCTION count_down(n int) RETURNS void AS $$
            BEGIN
                WHILE n > 0 LOOP
                    n := n - 1;
                END LOOP;
            END;
            $$ LANGUAGE plpgsql;",
        );
        let Some(Node::StmtWhile(stmt)) = &body.body[0].node else {
            panic!("{body:#?}");
        };
        assert_eq!(stmt.cond.as_ref().unwrap().query, "n > 0");
        assert!(matches!(stmt.body[0].node, Some(Node::StmtAssign(_))));
    }

    #[test]
    fn reports_syntax_errors() {
        let err = parse_plpgsql(
            "create function f() returns int language plpgsql as $$ begin retur 1; end $$",
        )
        .unwrap_err();
        assert_eq!(
            err,
            Error::Plpgsql {
                message: r#"syntax error at or near "retur""#.to_string(),
                lineno: Some(1),
            }
        );
        assert_eq!(err.near(), Some("retur"));
    }

    #[test]
    fn keeps_the_line_of_the_error() {
        let line_and_token = |body: &str| {
            let err = parse_plpgsql(&format!(
                "create function f() returns void language plpgsql as $$\n{body}$$"
            ))
            .unwrap_err();
            let Error::Plpgsql { lineno, .. } = err else {
                panic!("{err:?}");
            };
            (lineno, err.near().map(str::to_owned))
        };
        assert_eq!(
            line_and_token("begin\n  null;\n  raise notice 'x' 'y';\nend\n"),
            (Some(4), Some("'y'".to_owned()))
        );
        // A line before the error: PL/pgSQL locates a SQL statement after it parsed it, the
        // block at its end, and `NULL` not at all.
        assert_eq!(
            line_and_token("begin\n  null;\n  select from from;\nend\n"),
            (Some(1), Some("from".to_owned()))
        );
        assert_eq!(
            line_and_token("begin\n  null;\n  return 1;\nend\n"),
            (Some(4), None)
        );
    }

    #[test]
    fn parses_one_function_per_statement() {
        let result = parse_plpgsql(
            "CREATE FUNCTION foo() RETURNS void AS $$ BEGIN NULL; END; $$ LANGUAGE plpgsql;
            DO $$ BEGIN PERFORM 1; END $$;
            CREATE FUNCTION bar() RETURNS int AS 'select 1' LANGUAGE sql;",
        )
        .unwrap();
        assert!(result.function().is_none());
        let functions = result.functions();
        assert_eq!(functions.len(), 3);
        // libpg_query has no catalog to format the signature from.
        assert_eq!(functions[0].fn_signature, "plpgsql_function");
        assert_eq!(functions[1].fn_signature, "inline_code_block");
        // A function in another language has no body.
        assert!(functions[2].action.is_none());
    }

    #[test]
    fn walks_nested_blocks_and_exception_handlers() {
        let result = parse_plpgsql(
            "create function f(a int) returns void language plpgsql as $$
            begin
              begin
                if a > 0 then
                  insert into t values (a);
                elsif a < 0 then
                  delete from t;
                else
                  perform g();
                end if;
              exception
                when division_by_zero or unique_violation then
                  raise notice 'failed: %', sqlerrm;
                when others then
                  null;
              end;
            exception when others then
              update t set a = 0;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        // The handlers of the function's block are those of a block that PL/pgSQL wraps the
        // body in.
        let conditions: Vec<Vec<_>> = function
            .statements()
            .filter_map(|stmt| match &stmt.node {
                Some(Node::StmtBlock(block)) => block.exceptions.as_ref(),
                _ => None,
            })
            .flat_map(|exceptions| &exceptions.exc_list)
            .map(|handler| {
                handler
                    .conditions
                    .iter()
                    .map(|condition| condition.condname.as_str())
                    .collect()
            })
            .collect();
        assert_eq!(
            conditions,
            [
                vec!["others"],
                vec!["division_by_zero", "unique_violation"],
                vec!["others"],
            ]
        );
        let expressions: Vec<_> = function
            .expressions()
            .map(|expr| expr.query.as_str())
            .collect();
        assert_eq!(
            expressions,
            [
                "a > 0",
                "a < 0",
                "insert into t values (a)",
                "delete from t",
                "SELECT g()",
                "sqlerrm",
                "update t set a = 0",
            ]
        );
    }

    #[test]
    fn parses_for_loops_over_queries() {
        let result = parse_plpgsql(
            "create function f() returns setof int language plpgsql as $$
            declare r record;
            begin
              for r in select id from t where id > 0 loop
                return next r.id;
              end loop;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let Some(Node::StmtFors(stmt)) = &function.action.as_ref().unwrap().body[0].node else {
            panic!("{function:#?}");
        };
        let query = stmt.query.as_ref().unwrap();
        assert_eq!(query.query, "select id from t where id > 0");
        assert!(query.is_statement());
        // The loop variable is an index into the datums.
        let Some(Datum::Rec(rec)) = &function.datums[stmt.var_dno as usize].node else {
            panic!("{function:#?}");
        };
        assert_eq!(rec.refname, "r");
        let Some(Node::StmtReturnNext(next)) = &stmt.body[0].node else {
            panic!("{stmt:#?}");
        };
        let expr = next.expr.as_ref().unwrap();
        assert_eq!(expr.query, "r.id");
        assert!(!expr.is_statement());
    }

    #[test]
    fn parses_return_query() {
        let result = parse_plpgsql(
            "create function f(a int) returns setof int language plpgsql as $$
            begin
              return query select a;
              return query execute 'select $1' using a;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let body = &function.action.as_ref().unwrap().body;
        let Some(Node::StmtReturnQuery(stmt)) = &body[0].node else {
            panic!("{function:#?}");
        };
        assert_eq!(stmt.query.as_ref().unwrap().query, "select a");
        assert!(body[0].dynamic_query().is_none());
        let dynamic = body[1].dynamic_query().unwrap();
        assert_eq!(dynamic.query, "'select $1'");
        assert_eq!(body[1].expressions().len(), 2);
    }

    #[test]
    fn parses_dynamic_execute() {
        let result = parse_plpgsql(
            "create function f(name text) returns void language plpgsql as $$
            declare n int;
            begin
              execute format('select count(*) from %I', name) into strict n using name;
              for n in execute 'select 1' loop end loop;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let body = &function.action.as_ref().unwrap().body;
        let Some(Node::StmtDynexecute(stmt)) = &body[0].node else {
            panic!("{function:#?}");
        };
        assert!(stmt.into && stmt.strict);
        assert_eq!(
            body[0].dynamic_query().unwrap().query,
            "format('select count(*) from %I', name)"
        );
        assert_eq!(stmt.params[0].query, "name");
        let Some(Datum::Row(row)) = &function.datums[stmt.target_dno as usize].node else {
            panic!("{function:#?}");
        };
        let Some(Datum::Var(n)) = &function.datums[row.fields[0].varno as usize].node else {
            panic!("{function:#?}");
        };
        assert_eq!(n.refname, "n");
        assert_eq!(body[1].dynamic_query().unwrap().query, "'select 1'");
    }

    #[test]
    fn has_the_lines_of_statements() {
        let result = parse_plpgsql(
            "create function f(a int) returns int language plpgsql as $$
            declare
              x int := a;
            begin
              x := x + 1;
              if x > 1 then
                return x;
              end if;
              return 0;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let action = function.action.as_ref().unwrap();
        // Lines are counted from the line of the opening `$$`.
        assert_eq!(action.lineno, 4);
        let lines: Vec<_> = function.statements().map(PLpgSqlStmt::lineno).collect();
        // There are no columns or offsets.
        assert_eq!(lines, [5, 6, 7, 9]);
        let lines: Vec<_> = function.datums.iter().map(PLpgSqlDatum::lineno).collect();
        // The parameter and `found` are declared by PL/pgSQL.
        assert_eq!(lines, [Some(0), Some(0), Some(3)]);
        let Some(Datum::Var(x)) = &function.datums[2].node else {
            panic!("{function:#?}");
        };
        assert_eq!((x.refname.as_str(), x.lineno), ("x", 3));
    }

    #[test]
    fn has_the_labels_of_blocks_and_loops() {
        let result = parse_plpgsql(
            "create function f() returns void language plpgsql as $$
            <<outer>>
            declare i int;
            begin
              <<ints>> for i in 1..3 loop
                exit outer when i > 1;
              end loop;
              for i in 1..3 loop null; end loop;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let labels: Vec<_> = function.statements().map(PLpgSqlStmt::label).collect();
        // The label of `EXIT` names the block, it doesn't declare one.
        assert_eq!(labels, [Some("outer"), Some("ints"), None, None, None]);
    }

    #[test]
    fn has_the_types_of_variables() {
        let result = parse_plpgsql(
            "create function f(a int) returns void language plpgsql as $$
            declare
              t text[] not null := '{}';
              v varchar(10);
              c cursor (k int) for select k;
            begin
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let types: Vec<_> = function
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(Datum::Var(var)) => {
                    let datatype = var.datatype.as_ref().unwrap();
                    Some((
                        var.refname.as_str(),
                        datatype.typname.as_str(),
                        datatype.typoid,
                        datatype.atttypmod,
                        datatype.origtypname.is_some(),
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            types,
            [
                ("a", "int4", 23, -1, false),
                ("found", "bool", 16, -1, false),
                ("t", "_text", 1009, -1, false),
                // Without a catalog, the type modifier is lost, and the type name as written is
                // only kept for composite types.
                ("v", "varchar", 1043, -1, false),
                ("k", "int4", 23, -1, false),
                ("c", "refcursor", 1790, -1, false),
            ]
        );
        let defaults: Vec<_> = function
            .expressions()
            .map(|expr| expr.query.as_str())
            .collect();
        assert_eq!(defaults, ["'{}'", "select k"]);
    }

    #[test]
    fn recognises_composite_type_errors() {
        assert!(
            Error::Plpgsql {
                message: r#""v_row.id" is not a known variable"#.to_string(),
                lineno: None,
            }
            .is_false_positive_without_catalog("")
        );
        assert!(
            !Error::Plpgsql {
                message: r#""v_id" is not a known variable"#.to_string(),
                lineno: None,
            }
            .is_false_positive_without_catalog("")
        );
    }

    #[test]
    fn recognises_errors_on_functions_valid_without_a_catalog() {
        for input in [
            // A field of a variable of unknown type.
            "create function f() returns void language plpgsql as $$ declare u auth.users; begin u.id := 1; end $$",
            "create function f(u auth.users) returns void language plpgsql as $$ begin u.id := 1; end $$",
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 'sad', 1 into m, x; end $$",
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 1, 'sad' into x, m; end $$",
            "create function f() returns void language plpgsql as $$ declare c cursor for select 1, 'sad'; m mood; x int; begin open c; fetch c into m, x; end $$",
            "create function f() returns void language plpgsql as $$ declare m mood; begin get diagnostics m = row_count; end $$",
            "create function f(m mood) returns void language plpgsql as $$ declare x int; begin select 'sad', 1 into m, x; end $$",
            // `m` may be the enum, which only the scopes tell.
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 'sad', 1 into m, x; declare m record; begin end; end $$",
        ] {
            let err = parse_plpgsql(input).expect_err(input);
            assert!(
                err.is_false_positive_without_catalog(input),
                "{input}: {err}"
            );
        }
    }

    #[test]
    fn recognises_record_variables_in_a_multiple_item_into_list() {
        for input in [
            "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into r, x; end $$",
            "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into x, r; end $$",
            "create function f() returns void language plpgsql as $$ declare r pg_catalog.record; x int; begin select 1, 2 into strict r, x; end $$",
            "create function f(r record) returns void language plpgsql as $$ declare x int; begin select 1, 2 into r, x; end $$",
            "create function f() returns void language plpgsql as $$ declare r record; begin get diagnostics r = row_count; end $$",
        ] {
            let err = parse_plpgsql(input).expect_err(input);
            assert!(
                !err.is_false_positive_without_catalog(input),
                "{input}: {err}"
            );
        }
    }

    #[test]
    fn performs_of_plpgsql_check_pragmas() {
        let function = parse_plpgsql(
            "create function f() returns void language plpgsql as $$
            begin
                perform plpgsql_check_pragma('disable:check');
                perform 'PRAGMA:enable:check';
                perform 'pragmatic';
                perform pg_sleep(1);
                raise notice 'pragma:x';
            end $$",
        )
        .unwrap()
        .into_functions()
        .remove(0);
        let pragmas: Vec<bool> = function
            .statements()
            .map(PLpgSqlStmt::is_plpgsql_check_pragma)
            .collect();
        assert_eq!(pragmas, [true, true, false, false, false, false]);
    }
}
