use std::ffi::{CStr, CString};
use std::sync::LazyLock;

use regex::Regex;

use crate::bindings::*;
use crate::error::*;
use crate::protobuf::Token;
use crate::{Identifier, NameParts, NodeEnum};

/// An experimental API which parses a PLPGSQL function. This drops the returned structure and
/// returns only a Result<()>, see [`parse_plpgsql_json`] for the structure.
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
/// ```
pub fn parse_plpgsql(stmt: &str) -> Result<()> {
    parse_plpgsql_json(stmt).map(|_| ())
}

/// Parses a PLPGSQL function like [`parse_plpgsql`], and returns libpg_query's parse tree of the
/// function as JSON: an array with one `{"PLpgSQL_function": ...}` object.
///
/// # Example
///
/// ```rust
/// let json = pgls_query::parse_plpgsql_json("
///     CREATE FUNCTION f() RETURNS void AS $$
///     BEGIN
///         CREATE TABLE t (a int);
///     END;
///     $$ LANGUAGE plpgsql;
/// ")
/// .unwrap();
/// assert!(json.contains("CREATE TABLE t (a int)"));
/// ```
pub fn parse_plpgsql_json(stmt: &str) -> Result<String> {
    let input = CString::new(stmt)?;
    let result = unsafe { pg_query_parse_plpgsql(input.as_ptr()) };
    let structure = if !result.error.is_null() {
        let message = unsafe { CStr::from_ptr((*result.error).message) }
            .to_string_lossy()
            .to_string();
        Err(Error::Parse(message))
    } else if result.plpgsql_funcs.is_null() {
        Err(Error::Parse("no PL/pgSQL function".to_string()))
    } else {
        Ok(unsafe { CStr::from_ptr(result.plpgsql_funcs) }
            .to_string_lossy()
            .into_owned())
    };
    unsafe { pg_query_free_plpgsql_parse_result(result) };
    structure
}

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
    /// Whether [`parse_plpgsql`] reports this error on `create_function`, the text of the
    /// `CREATE FUNCTION` statement it parsed, while the function may be valid, because
    /// libpg_query compiles it without a catalog: it doesn't know the fields of a composite type
    /// or any type outside `pg_catalog`.
    ///
    /// Cost: for an error about a record variable in an `INTO` list, parsing and scanning
    /// `create_function`, see [`FunctionVariables::new`]; nothing for any other error.
    pub fn is_false_positive_without_catalog(&self, create_function: &str) -> bool {
        let Error::Parse(message) = self else {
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

    #[test]
    fn recognises_composite_type_errors() {
        assert!(
            Error::Parse(r#""v_row.id" is not a known variable"#.to_string())
                .is_false_positive_without_catalog("")
        );
        assert!(
            !Error::Parse(r#""v_id" is not a known variable"#.to_string())
                .is_false_positive_without_catalog("")
        );
    }

    #[test]
    fn recognises_errors_on_functions_valid_without_a_catalog() {
        for input in [
            "create function f(x my_enum[]) returns void language plpgsql as $$ begin end $$",
            "create function f() returns my_enum[] language plpgsql as $$ begin return null; end $$",
            "create function f() returns void language plpgsql as $$ declare u auth.users; begin end $$",
            "create function f(variadic b int[]) returns void language plpgsql as $$ begin end $$",
            "create function f() returns void language plpgsql as $$ declare x my_type[]; begin end $$",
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
}
