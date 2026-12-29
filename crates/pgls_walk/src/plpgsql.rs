//! What running a PL/pgSQL function may do, from libpg_query's parse tree of its body.

use pgls_query::{
    Identifier, NodeEnum,
    protobuf::{PLpgSqlExpr, PLpgSqlFunction, Token},
};
use pgls_query_ext::plpgsql_body::PlpgsqlBody;

use crate::is_plain_query;

/// How many statements and expressions of a function's body [`may_change_catalog`] looks at. A
/// hundred thousand only stops generated input, and looking at them takes a few milliseconds.
const PLPGSQL_NODES_MAX: usize = 100_000;

/// Whether running the PL/pgSQL function `function`, the parse tree of `body`, the body of a
/// `CREATE FUNCTION` statement or a `DO` block, may change the catalog. It may if its body has
///
/// - a SQL statement that isn't a plain query, see [`is_plain_query`]. PL/pgSQL takes the
///   `INTO` of a `SELECT` out of the statement, so `SELECT ... INTO var` is a plain query, and
///   `EXPLAIN` runs at most the statement it explains, like the `EXPLAIN` wrappers of Postgres'
///   regression tests: `FOR line IN EXPLAIN (ANALYZE) SELECT ...`.
/// - dynamic SQL: `EXECUTE`, `FOR ... IN EXECUTE`, `OPEN ... FOR EXECUTE` and
///   `RETURN QUERY EXECUTE`, whose statements are only known when they run. A string constant,
///   like `EXECUTE 'DROP INDEX i'`, is the statement it runs, and so is the value of a variable
///   that is certainly one, like `'DROP INDEX i'` of `sql := 'DROP INDEX i'; EXECUTE sql`, see
///   [`PlpgsqlBody::dynamic_values`].
/// - a call of a function for which `calls_catalog_function` is true. The statements of the
///   body are parsed and passed to it; in expressions, like `x := f(y)`, any name followed by
///   `(` counts as a call to the function `is_catalog_function` tells about.
///
/// It may also when the body has more than [`PLPGSQL_NODES_MAX`] statements and expressions.
///
/// Cost: parsing each SQL statement of the body with the SQL parser, and
/// [`PlpgsqlBody::dynamic_values`] once the body runs dynamic SQL whose query isn't a string
/// constant. Expressions are only scanned when `any_catalog_function`: the file created a
/// function that may change the catalog, or the walk has a database.
pub(crate) fn may_change_catalog(
    body: &PlpgsqlBody,
    function: &PLpgSqlFunction,
    calls_catalog_function: impl Fn(&NodeEnum) -> bool,
    is_catalog_function: impl Fn(&str) -> bool,
    any_catalog_function: bool,
) -> bool {
    let mut visited = 0;
    let mut too_many = || {
        visited += 1;
        let too_many = visited > PLPGSQL_NODES_MAX;
        if too_many {
            tracing::warn!(
                "stopped looking at a PL/pgSQL function body after {PLPGSQL_NODES_MAX} statements and expressions"
            );
        }
        too_many
    };
    let mut values = None;
    for (index, stmt) in function.statements().enumerate() {
        if too_many() {
            return true;
        }
        if let Some(dynamic) = stmt.dynamic_query() {
            let sql = dynamic.string_constant().or_else(|| {
                values
                    .get_or_insert_with(|| body.dynamic_values(function))
                    .get(index)
                    .copied()
                    .flatten()?
                    .string_constant()
            });
            let Some(sql) = sql else {
                return true;
            };
            if statement_may_change_catalog(&sql, &calls_catalog_function) {
                return true;
            }
        }
    }
    for expr in function.expressions() {
        if too_many() {
            return true;
        }
        if expression_may_change_catalog(
            expr,
            &calls_catalog_function,
            &is_catalog_function,
            any_catalog_function,
        ) {
            return true;
        }
    }
    false
}

/// Whether running `expr`, an expression of the body, may change the catalog, see
/// [`may_change_catalog`].
fn expression_may_change_catalog(
    expr: &PLpgSqlExpr,
    calls_catalog_function: &impl Fn(&NodeEnum) -> bool,
    is_catalog_function: &impl Fn(&str) -> bool,
    any_catalog_function: bool,
) -> bool {
    if expr.is_statement() {
        return statement_may_change_catalog(&expr.query, calls_catalog_function);
    }
    any_catalog_function && calls_by_name(&expr.query, is_catalog_function)
}

/// Whether running the SQL statement `sql` may change the catalog: if it isn't a plain query or
/// the `EXPLAIN` of one, calls a function for which `calls_catalog_function` is true, or doesn't
/// parse.
fn statement_may_change_catalog(
    sql: &str,
    calls_catalog_function: &impl Fn(&NodeEnum) -> bool,
) -> bool {
    let Some(root) = pgls_query::parse(sql)
        .ok()
        .and_then(|parsed| parsed.into_root())
    else {
        return true;
    };
    let runs = match &root {
        NodeEnum::ExplainStmt(explain) => {
            match explain
                .query
                .as_deref()
                .and_then(|query| query.node.as_ref())
            {
                Some(query) => query,
                None => return true,
            }
        }
        root => root,
    };
    !is_plain_query(runs) || calls_catalog_function(&root)
}

/// Whether a name in `expr` that is followed by `(` is one for which `is_function` is true.
/// Expressions that can't be scanned may call any function.
fn calls_by_name(expr: &str, is_function: &impl Fn(&str) -> bool) -> bool {
    let Ok(scanned) = pgls_query::scan(expr) else {
        return true;
    };
    let tokens: Vec<_> = scanned
        .tokens
        .iter()
        .filter(|token| !matches!(token.token(), Token::SqlComment | Token::CComment))
        .collect();
    tokens.windows(2).any(|pair| {
        let [name, next] = pair else {
            return false;
        };
        next.token() == Token::Ascii40
            && name
                .text(expr)
                .is_some_and(|name| is_function(&Identifier::new(name).name()))
    })
}

#[cfg(test)]
mod tests {
    use pgls_query_ext::plpgsql_body::PlpgsqlBody;
    use pgls_query_ext::plpgsql_compile::PlpgsqlCompiled;

    use super::may_change_catalog;

    /// The body of `create_function`.
    fn body(create_function: &str) -> PlpgsqlBody {
        let ast = pgls_query::parse(create_function)
            .unwrap()
            .into_root()
            .unwrap();
        PlpgsqlBody::of(&ast, create_function).expect("a PL/pgSQL body")
    }

    fn plpgsql(body: &str) -> String {
        format!(
            "create function f(a int) returns void language plpgsql as $$
            declare x int;
            begin
            {body}
            end $$;"
        )
    }

    /// Whether the function with `body` may change the catalog, when `make_table` is the only
    /// function of the file that may.
    fn changes(body: &str) -> bool {
        let is_catalog_function = |name: &str| name == "make_table";
        let body = self::body(&plpgsql(body));
        may_change_catalog(
            &body,
            body.function().expect("a body that compiles"),
            |stmt| {
                stmt.iter().any(|node| {
                    let pgls_query::NodeRef::FuncCall(call) = node else {
                        return false;
                    };
                    call.funcname
                        .last()
                        .and_then(pgls_query::Node::string_value)
                        .is_some_and(is_catalog_function)
                })
            },
            is_catalog_function,
            true,
        )
    }

    #[test]
    fn statements_that_change_the_catalog() {
        assert!(changes("create table t (a int);"));
        assert!(changes(
            "if a > 0 then create materialized view v as select 1; end if;"
        ));
        assert!(changes("drop index i;"));
        assert!(changes("call p();"));
        assert!(changes(
            "for x in explain analyze create table t as select 1 loop end loop;"
        ));
        assert!(changes(
            "for x in explain select make_table() loop end loop;"
        ));
    }

    #[test]
    fn plain_queries() {
        assert!(!changes("insert into t values (a);"));
        assert!(!changes("select a into x from t;"));
        assert!(!changes("perform other(a);"));
        assert!(!changes(
            "for x in select a from t loop update t set a = x; end loop;"
        ));
        assert!(!changes(
            "for x in explain (analyze, costs off) select a from t loop end loop;"
        ));
        assert!(!changes("x := other(a) + 1; return;"));
    }

    #[test]
    fn dynamic_sql() {
        assert!(changes("execute 'drop index i';"));
        assert!(changes("execute 'select make_table()';"));
        assert!(changes("execute format('select %s', a);"));
        assert!(changes("execute 'select ' || a;"));
        assert!(changes(
            "for x in execute 'create table t ()' loop end loop;"
        ));
        assert!(changes("execute 'explain analyze ' || a;"));
        assert!(!changes("execute 'select 1';"));
        assert!(!changes("for x in execute 'select 1' loop end loop;"));
        assert!(!changes(
            "execute 'select a from t where a = $1' into x using a;"
        ));
    }

    #[test]
    fn dynamic_sql_of_variables_with_a_certain_value() {
        let traced = |body: &str| changes(&format!("declare sql text; begin {body} end;"));
        assert!(!traced("sql := 'insert into t values (1)'; execute sql;"));
        assert!(!changes(
            "declare sql text := 'select 1'; begin for x in execute sql loop end loop; end;"
        ));
        assert!(traced("sql := 'create table t (a int)'; execute sql;"));
        assert!(traced("sql := 'select make_table()'; execute sql;"));
        // Values that aren't certainly one constant.
        assert!(traced(
            "sql := 'select 1'; if a > 0 then sql := 'drop table t'; end if; execute sql;"
        ));
        assert!(traced("sql := 'select ' || a; execute sql;"));
        assert!(traced("execute sql;"));
    }

    #[test]
    fn calls_to_functions_that_change_the_catalog() {
        assert!(changes("perform make_table();"));
        assert!(changes("insert into t select make_table();"));
        assert!(changes("x := make_table() + 1;"));
        assert!(changes("if \"make_table\"() then return; end if;"));
        assert!(changes("if public.MAKE_TABLE() then return; end if;"));
        assert!(changes("x := make_table /* c */ ();"));
        assert!(changes("x := make_table -- c\n ();"));
        assert!(!changes("x := make_table + 1;"));
    }

    #[test]
    fn bodies_that_dont_parse() {
        // Like Postgres, libpg_query parses the SQL statements of the body too.
        for create_function in [
            plpgsql("create tabel t (a int);"),
            plpgsql("if a > 0 then return;"),
            "create function f() returns void language plpgsql as $$begin$$;".to_string(),
        ] {
            assert!(
                matches!(
                    body(&create_function).compiled(),
                    PlpgsqlCompiled::Rejected(_)
                ),
                "{create_function}"
            );
        }
    }
}
