use std::borrow::Cow;
use std::ffi::{CStr, CString};
use std::sync::LazyLock;

use prost::Message;
use regex::Regex;

use crate::bindings::*;
use crate::error::*;
use crate::protobuf::{self, FunctionParameterMode, KeywordKind, PLpgSqlFunction, Token};
use crate::{NodeEnum, parse, scan};

/// Parses the PL/pgSQL functions of the `CREATE FUNCTION`, `CREATE PROCEDURE` and `DO` statements
/// in `stmt`, one per statement, and returns libpg_query's parse trees of them. Their SQL
/// statements and expressions are kept as text, see [`protobuf::PLpgSqlExpr`].
///
/// libpg_query has no catalog, so it fails on some functions that Postgres accepts, see
/// [`Error::needs_catalog`] and [`Error::record_variable`]. `pgls_query_ext`'s `PlpgsqlCompiled`
/// compiles such functions again with variables of unknown type, and tells which of its errors
/// are false.
///
/// A function with more than [`FUNCTION_ARGUMENTS_MAX`] arguments is an error, like in Postgres.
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
    reject_too_many_arguments(stmt)?;
    let input = CString::new(without_schemas(stmt).as_ref())?;
    let result = unsafe { pg_query_parse_plpgsql_protobuf(input.as_ptr()) };
    let parse_result = if !result.error.is_null() {
        let message = unsafe { CStr::from_ptr((*result.error).message) }
            .to_string_lossy()
            .to_string();
        let context = unsafe { (*result.error).context };
        let lineno = (!context.is_null())
            .then(|| Error::plpgsql_lineno(&unsafe { CStr::from_ptr(context) }.to_string_lossy()))
            .flatten();
        Err(Error::too_deep(&message).unwrap_or(Error::Plpgsql { message, lineno }))
    } else {
        let data = unsafe {
            std::slice::from_raw_parts(result.parse_tree.data as *const u8, result.parse_tree.len)
        };
        protobuf::PLpgSqlParseResult::decode(data)
            .map_err(Error::from)
            .map(PlpgsqlParseResult::new)
    };
    unsafe { pg_query_free_plpgsql_protobuf_parse_result(result) };
    parse_result
}

/// `stmt` with the functions and procedures it creates named without their schema: `f` for `app.f`.
/// PL/pgSQL qualifies the parameters with the name of the function, like `f.a := 1`, and
/// libpg_query takes the [first part] of the name for it, `app`. It then rejects `f.a`, which
/// Postgres accepts, and accepts `app.a`, which Postgres rejects.
///
/// The bodies stay as they are, so the lines of statements and errors in them do too.
///
/// Cost: a scan of `stmt`, in which a body is a single token.
///
/// [first part]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/pg_query_parse_plpgsql.c#L302
fn without_schemas(stmt: &str) -> Cow<'_, str> {
    // libpg_query reports the error of a text that doesn't scan.
    let Ok(scanned) = scan(stmt) else {
        return Cow::Borrowed(stmt);
    };
    let tokens: Vec<_> = scanned
        .tokens
        .iter()
        .filter(|token| !matches!(token.token(), Token::SqlComment | Token::CComment))
        .collect();
    let mut output = String::new();
    let mut copied = 0;
    for (index, pair) in tokens.windows(2).enumerate() {
        // `CREATE FUNCTION` or `CREATE OR REPLACE FUNCTION`, not `EXECUTE FUNCTION`.
        let [before, keyword] = pair else { continue };
        if !matches!(before.token(), Token::Create | Token::Replace)
            || !matches!(keyword.token(), Token::Function | Token::Procedure)
        {
            continue;
        }
        let mut name = tokens.iter().skip(index + 2);
        let Some(first) = name.next() else { continue };
        let mut last = None;
        while name.next().is_some_and(|dot| dot.token() == Token::Ascii46) {
            last = name.next();
        }
        let (Some(first), Some(last)) = (first.range(), last) else {
            continue;
        };
        let (Some(range), Some(text)) = (last.range(), last.text(stmt)) else {
            continue;
        };
        let Some(before) = stmt.get(copied..first.start().into()) else {
            continue;
        };
        output.push_str(before);
        // After a dot, a reserved keyword is a name without quotes too.
        if last.keyword_kind() == KeywordKind::NoKeyword {
            output.push_str(text);
        } else {
            output.push('"');
            output.push_str(&text.to_ascii_lowercase());
            output.push('"');
        }
        copied = range.end().into();
    }
    if copied == 0 {
        return Cow::Borrowed(stmt);
    }
    output.push_str(stmt.get(copied..).unwrap_or_default());
    Cow::Owned(output)
}

/// The most input arguments of a function, Postgres' [`FUNC_MAX_ARGS`]. libpg_query is compiled
/// with it: PL/pgSQL's compiler copies the arguments into an array of this size.
///
/// [`FUNC_MAX_ARGS`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/pg_config_manual.h#L45
const FUNCTION_ARGUMENTS_MAX: usize = 100;

/// Fails like Postgres' [`ProcedureCreate`] if `stmt` has a function with more than
/// [`FUNCTION_ARGUMENTS_MAX`] input arguments: `IN`, `INOUT` and `VARIADIC` ones, but not `OUT`
/// ones and the columns of `RETURNS TABLE`. PL/pgSQL's compiler relies on that check, which
/// libpg_query leaves out: it writes the variables of the arguments past the end of
/// [`fn_argvarnos`], which corrupts the memory of the process or crashes it.
///
/// Cost: O(bytes) to count commas, and a parse of `stmt`, without the bodies of its functions, if
/// it has enough of them for that many arguments.
///
/// [`ProcedureCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L148-L154
/// [`fn_argvarnos`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L711-L713
fn reject_too_many_arguments(stmt: &str) -> Result<()> {
    let commas = stmt.bytes().filter(|&byte| byte == b',').count();
    if commas < FUNCTION_ARGUMENTS_MAX {
        return Ok(());
    }
    let parsed = match parse(stmt) {
        Ok(parsed) => parsed,
        // The PL/pgSQL parser reports it.
        Err(Error::Parse(_)) => return Ok(()),
        // The arguments can't be counted, so it isn't safe to compile the function.
        Err(error) => return Err(error),
    };
    // libpg_query compiles only top-level statements: `raw_expression_tree_walker` doesn't reach
    // a function inside another statement.
    let too_many = parsed.stmts().into_iter().any(|stmt| {
        let NodeEnum::CreateFunctionStmt(create_fn) = stmt else {
            return false;
        };
        let arguments = create_fn.parameters.iter().filter(|parameter| {
            matches!(&parameter.node, Some(NodeEnum::FunctionParameter(parameter))
            if !matches!(
                parameter.mode(),
                FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable
            ))
        });
        arguments.count() > FUNCTION_ARGUMENTS_MAX
    });
    if too_many {
        return Err(Error::Plpgsql {
            message: format!("functions cannot have more than {FUNCTION_ARGUMENTS_MAX} arguments"),
            lineno: None,
        });
    }
    Ok(())
}

/// The result of parsing PL/pgSQL functions, see [`parse_plpgsql`].
#[derive(Debug)]
pub struct PlpgsqlParseResult {
    /// One per `CREATE FUNCTION`, `CREATE PROCEDURE` and `DO` statement of the input, in order. A
    /// function in another language has no body (`action`).
    functions: Vec<PLpgSqlFunction>,
}

impl PlpgsqlParseResult {
    /// libpg_query leaves out the function of a statement in another language.
    pub fn new(protobuf: protobuf::PLpgSqlParseResult) -> Self {
        let functions = protobuf
            .functions
            .into_iter()
            .map(|raw| raw.function.unwrap_or_default())
            .collect();
        Self { functions }
    }

    /// The parsed function, if there is exactly one.
    pub fn function(&self) -> Option<&PLpgSqlFunction> {
        match self.functions.as_slice() {
            [function] => Some(function),
            _ => None,
        }
    }

    /// The parsed functions, one per `CREATE FUNCTION`, `CREATE PROCEDURE` and `DO` statement.
    pub fn functions(&self) -> &[PLpgSqlFunction] {
        &self.functions
    }

    pub fn functions_mut(&mut self) -> &mut [PLpgSqlFunction] {
        &mut self.functions
    }

    pub fn into_functions(self) -> Vec<PLpgSqlFunction> {
        self.functions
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

/// See [`RecordVariableError::IntoList`].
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

    /// Whether [`parse_plpgsql`] reports this error on a function that may be valid, because
    /// libpg_query compiles it without a catalog: it doesn't know the fields of a composite type
    /// or any type outside `pg_catalog`. See [`Self::record_variable`] for errors about
    /// variables it reads as `record`.
    pub fn needs_catalog(&self) -> bool {
        match self {
            Error::Plpgsql { message, .. } => {
                COMPOSITE_TYPE_ERROR_RE.is_match(message)
                    || NO_CATALOG_ERRORS
                        .iter()
                        .any(|error| message.contains(error))
            }
            _ => false,
        }
    }

    /// The error of [`parse_plpgsql`] about a variable that PL/pgSQL reads as a record, which
    /// libpg_query also raises for a variable of an unknown type, like an enum, because it reads
    /// the type as `record`. Postgres raises it only for a variable it reads as a record.
    pub fn record_variable(&self) -> Option<RecordVariableError<'_>> {
        let Error::Plpgsql { message, .. } = self else {
            return None;
        };
        if message.contains(RECORD_IN_INTO_LIST_ERROR) {
            return Some(RecordVariableError::IntoList);
        }
        let name = NOT_SCALAR_ERROR_RE.captures(message)?.get(1)?;
        Some(RecordVariableError::NotScalar(name.as_str()))
    }
}

/// An error of [`parse_plpgsql`] about a record variable, see [`Error::record_variable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordVariableError<'a> {
    /// `record variable cannot be part of multiple-item INTO list`, about the first variable of
    /// an `INTO` list of more than one.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3614-L3627
    IntoList,
    /// `"m" is not a scalar variable`, about the variable `m`, a later variable of an `INTO`
    /// list or the target of `GET DIAGNOSTICS`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3678-L3687
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1160-L1174
    NotScalar(&'a str),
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

    /// `count` parameters of type `int`, each after `mode`.
    fn parameters(mode: &str, count: usize) -> String {
        vec![format!("{mode} int"); count].join(", ")
    }

    /// The function's name qualifies its parameters, not its schema, checked with Postgres 15.
    #[test]
    fn parameters_are_qualified_with_the_name_of_a_function_in_a_schema() {
        let function = |name: &str, qualifier: &str| {
            parse_plpgsql(&format!(
                "create or replace function {name}(a int) returns int language plpgsql as $$
                begin
                  {qualifier}.a := 1;
                  return a;
                end$$"
            ))
        };
        for (name, qualifier) in [
            ("f", "f"),
            ("app.f", "f"),
            ("db.app.f", "f"),
            ("app /* c */ . -- d\n f", "f"),
            ("\"My App\".\"F.x\"", "\"F.x\""),
            ("app.SELECT", "\"select\""),
            ("app.F", "f"),
        ] {
            let parsed = function(name, qualifier).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(parsed.functions().len(), 1, "{name}");
        }
        let error = function("app.f", "app").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("\"app.a\" is not a known variable")
        );
        // Lines count from the start of the body, also after a name over several lines.
        let lineno = |name: &str| match function(name, "g").unwrap_err() {
            Error::Plpgsql { lineno, .. } => lineno,
            error => panic!("{name}: {error}"),
        };
        assert!(lineno("f").is_some());
        assert_eq!(lineno("app\n\n.f"), lineno("f"));
    }

    #[test]
    fn only_created_functions_lose_their_schema() {
        assert_eq!(
            without_schemas(
                "create function a.f() returns int as 'x.y'; create procedure b.p() as 'z'; \
                 create trigger t before insert on c.t execute function c.f();"
            ),
            "create function f() returns int as 'x.y'; create procedure p() as 'z'; \
             create trigger t before insert on c.t execute function c.f();"
        );
        assert!(matches!(
            without_schemas("do $$begin end$$"),
            Cow::Borrowed(_)
        ));
    }

    /// PL/pgSQL's compiler writes past the end of an array of 100 arguments, which crashed the
    /// process at 120.
    #[test]
    fn rejects_functions_with_more_arguments_than_postgres_allows() {
        let body = "language plpgsql as $$begin null; end$$";
        for count in [101, 120, 400, 40_000] {
            for sql in [
                format!(
                    "create function f({}) returns void {body}",
                    parameters("", count)
                ),
                format!("create function f({}) {body}", parameters("inout", count)),
                format!("create procedure f({}) {body}", parameters("in", count)),
                format!(
                    "create function f({}, variadic int[]) returns void {body}",
                    parameters("", count - 1)
                ),
                format!(
                    "create function f({}) returns trigger {body}",
                    parameters("", count)
                ),
                format!(
                    "do $$begin null; end$$; create function f({}) returns void {body}",
                    parameters("", count)
                ),
            ] {
                let error = parse_plpgsql(&sql).unwrap_err();
                assert_eq!(
                    error,
                    Error::Plpgsql {
                        message: "functions cannot have more than 100 arguments".to_owned(),
                        lineno: None,
                    },
                    "{count}"
                );
                assert!(!error.needs_catalog());
            }
        }
    }

    /// Only input arguments count, and commas elsewhere don't.
    #[test]
    fn parses_functions_with_as_many_arguments_as_postgres_allows() {
        let body = "language plpgsql as $$begin null; end$$";
        let columns = (0..400)
            .map(|column| format!("c{column} int"))
            .collect::<Vec<_>>()
            .join(", ");
        for sql in [
            format!(
                "create function f({}) returns void {body}",
                parameters("", 100)
            ),
            format!("create function f({}) {body}", parameters("inout", 100)),
            format!(
                "create function f({}, variadic anyarray) returns void {body}",
                parameters("", 99)
            ),
            format!(
                "create function f({}, {}) {body}",
                parameters("in", 100),
                parameters("out", 400)
            ),
            format!(
                "create function f({}) returns table ({columns}) {body}",
                parameters("", 100)
            ),
            format!(
                "create function f(a int) returns void language plpgsql as $$begin perform g(1{}); end$$",
                ", 1".repeat(400)
            ),
        ] {
            let result = parse_plpgsql(&sql).unwrap_or_else(|error| panic!("{error}: {sql}"));
            assert!(
                result
                    .function()
                    .is_some_and(|function| function.action.is_some())
            );
        }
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

    /// The `lineno`s of a function, in the order of its parse tree.
    fn linenos(sql: &str) -> Vec<u32> {
        let function = parse_plpgsql(sql).unwrap().into_functions().remove(0);
        let tree = format!("{:?}", function.action.unwrap());
        tree.split("lineno: ")
            .skip(1)
            .map(|rest| {
                let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap();
                rest[..digits].parse().unwrap()
            })
            .collect()
    }

    /// A body with statements nested in `IF`, `ELSIF`, `ELSE`, `LOOP`, `WHILE`, `FOR`, `CASE`
    /// and blocks, which PL/pgSQL locates after the statements inside them. Each line on which
    /// PL/pgSQL locates something ends with `--@`.
    const NESTED_BODY: &str = "begin --@
  if a > 0 then --@
    x := 1; --@
    if a > 1 then --@
      loop --@
        exit when a > 2; --@
        while a < 3 loop --@
          a := a + 1; --@
        end loop;
      end loop;
    elsif a > 4 then --@
      case a --@
        when 5 then --@
          x := 5; --@
        when 6 then --@
          for i in 1..2 loop --@
            x := i; --@
          end loop;
        else
          x := 7; --@
      end case;
    else
      begin --@
        x := 8; --@
      exception
        when others then --@
          x := 9; --@
      end;
    end if;
  end if;
  return x; --@
end
";

    /// The lines of `body` that end with `--@`, in the function of [`function`]: PL/pgSQL counts
    /// from the `$$`, so the first line of `body` is the third.
    fn marked_lines(body: &str) -> Vec<u32> {
        body.split('\n')
            .zip(3..)
            .filter(|(line, _)| line.trim_end_matches('\r').ends_with("--@"))
            .map(|(_, lineno)| lineno)
            .collect()
    }

    fn function(body: &str, newline: &str) -> String {
        format!(
            "create function f(a int) returns int language plpgsql as $${newline}declare x int;{newline}{body}$$",
            body = body.replace('\n', newline)
        )
    }

    /// Thousands of nested and sequential statements, each located after its inner ones, which
    /// takes the line of a location before the current one from a table of line starts that
    /// `build.rs` patches into libpg_query.
    #[test]
    fn locates_statements_of_long_bodies_on_their_lines() {
        let mut body = String::new();
        for _ in 0..1000 {
            body.push_str(
                NESTED_BODY
                    .trim_start_matches("begin --@\n")
                    .trim_end_matches("end\n"),
            );
        }
        // prost decodes 100 levels of messages at most, two per `IF`.
        let nested = 40;
        for i in 0..nested {
            body.push_str(&format!("if a > {i} then --@\n"));
        }
        body.push_str("x := 0; --@\n");
        body.push_str(&"end if;\n".repeat(nested));
        let statements = body;
        let body = format!("begin --@\n{statements}end\n");
        for newline in ["\n", "\r\n"] {
            assert_eq!(
                linenos(&function(&body, newline)),
                marked_lines(&body),
                "{newline:?}"
            );
        }

        // The line of an error is that of the statement located last, here the outer `IF`,
        // located after the statements inside it.
        let body = format!("begin\n{statements}select from from;\nend\n");
        let outer_if = body
            .split('\n')
            .zip(3..)
            .filter(|(line, _)| line.starts_with("if a > 0 then"))
            .last()
            .map(|(_, lineno)| lineno);
        for newline in ["\n", "\r\n"] {
            let err = parse_plpgsql(&function(&body, newline)).unwrap_err();
            let Error::Plpgsql { lineno, .. } = err else {
                panic!("{err:?}");
            };
            assert_eq!(lineno, outer_if, "{newline:?}");
        }
    }

    #[test]
    fn parses_one_function_per_statement() {
        let result = parse_plpgsql(
            "CREATE FUNCTION foo() RETURNS void AS $$ BEGIN NULL; END; $$ LANGUAGE plpgsql;
            DO $$ BEGIN PERFORM 1; END $$;
            CREATE FUNCTION bar() RETURNS int AS 'select 1' LANGUAGE sql;
            CREATE FUNCTION baz() RETURNS int RETURN 1;",
        )
        .unwrap();
        assert!(result.function().is_none());
        let functions = result.functions();
        assert_eq!(functions.len(), 4);
        // libpg_query has no catalog to format the signature from.
        assert_eq!(functions[0].fn_signature, "plpgsql_function");
        assert_eq!(functions[1].fn_signature, "inline_code_block");
        // A function in another language has no body, nor has one with a SQL-standard body that
        // names no language: like Postgres, libpg_query takes it as a SQL function.
        assert!(functions[2].action.is_none());
        assert!(functions[3].action.is_none());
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
        let error = |message: &str| Error::Plpgsql {
            message: message.to_owned(),
            lineno: None,
        };
        assert!(error(r#""v_row.id" is not a known variable"#).needs_catalog());
        assert!(!error(r#""v_id" is not a known variable"#).needs_catalog());
    }

    #[test]
    fn recognises_record_variables_in_a_multiple_item_into_list() {
        for (input, expected) in [
            (
                "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into r, x; end $$",
                RecordVariableError::IntoList,
            ),
            (
                "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into x, r; end $$",
                RecordVariableError::NotScalar("r"),
            ),
            (
                "create function f() returns void language plpgsql as $$ declare r record; begin get diagnostics r = row_count; end $$",
                RecordVariableError::NotScalar("r"),
            ),
        ] {
            let err = parse_plpgsql(input).expect_err(input);
            assert_eq!(err.record_variable(), Some(expected), "{input}: {err}");
            assert!(!err.needs_catalog(), "{input}: {err}");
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
