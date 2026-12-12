//! The oracle of [`PlpgsqlCompiled::of`] over real-world SQL, for Postgres' regression suites
//! (`pgls_postgres_regress`) and the corpus check of `pgls_cli`.

use std::fmt;

use pgls_query::{Error, NodeEnum, parse};

use crate::plpgsql_body::PlpgsqlBody;
use crate::plpgsql_compile::PlpgsqlCompiled;

/// How [`PlpgsqlCompiled::of`] reads a PL/pgSQL function or `DO` block, like the workspace.
#[derive(Debug)]
pub enum PlpgsqlOutcome {
    /// It parses, and the tree fits the body, see [`PLpgSqlFunction::tree_problem`].
    ///
    /// [`PLpgSqlFunction::tree_problem`]: pgls_query::protobuf::PLpgSqlFunction::tree_problem
    Parsed,
    /// It fails with an error that the workspace doesn't report, because the function may be
    /// valid, see [`PlpgsqlCompiled::RejectedWithoutCatalog`].
    FailedWithoutCatalog(Error),
    /// It fails with an error that the workspace reports as a syntax error of the body.
    Failed(Error),
    /// It parses, but the tree doesn't fit the body.
    BadTree(String),
}

impl fmt::Display for PlpgsqlOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlpgsqlOutcome::Parsed => f.write_str("parsed"),
            PlpgsqlOutcome::FailedWithoutCatalog(error) => {
                write!(f, "failed without a catalog: {error}")
            }
            PlpgsqlOutcome::Failed(error) => write!(f, "failed: {error}"),
            PlpgsqlOutcome::BadTree(problem) => write!(f, "bad tree: {problem}"),
        }
    }
}

impl PlpgsqlOutcome {
    /// How [`PlpgsqlCompiled::of`] reads `statement`, if it is one `CREATE FUNCTION` or
    /// `CREATE PROCEDURE` in `LANGUAGE plpgsql` with a string body, or one `DO` block in
    /// PL/pgSQL. `None` for any other statement, for one that doesn't parse as SQL, and where
    /// the body isn't found, see [`PlpgsqlBody::of`]. Like
    /// libpg_query and Postgres, the language name is compared case-sensitively, after the grammar
    /// downcased it.
    pub fn of(statement: &str) -> Option<Self> {
        let parsed = parse(statement).ok()?;
        let root = parsed.root()?;
        // `DO` defaults to PL/pgSQL.
        let language = match root {
            NodeEnum::CreateFunctionStmt(create_fn) => create_fn.option_value("language"),
            NodeEnum::DoStmt(stmt) => Some(stmt.option_value("language").unwrap_or("plpgsql")),
            _ => return None,
        };
        if language != Some("plpgsql") {
            return None;
        }
        let body = PlpgsqlBody::of(root, statement)?;
        Some(match body.into_compiled() {
            PlpgsqlCompiled::Function(function) => match function.tree_problem(root.string_body()?)
            {
                Some(problem) => PlpgsqlOutcome::BadTree(problem),
                None => PlpgsqlOutcome::Parsed,
            },
            PlpgsqlCompiled::RejectedWithoutCatalog(error) => {
                PlpgsqlOutcome::FailedWithoutCatalog(error)
            }
            PlpgsqlCompiled::Rejected(error) => PlpgsqlOutcome::Failed(error),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_plpgsql_functions_and_do_blocks() {
        for (sql, outcome) in [
            (
                "create function f(a int) returns int language plpgsql as $$
                declare x int := a;
                begin
                  if x > 0 then return x; elsif x < 0 then return -x; end if;
                  execute 'select 1';
                  return 0;
                exception when others then return null;
                end $$",
                "parsed",
            ),
            ("do $$ begin perform 1; end $$", "parsed"),
            // The row of the `OUT` parameters is on line -1.
            (
                "create function f(out a int, out b int) language plpgsql as $$ begin end $$",
                "parsed",
            ),
            (
                "do language plpgsql $$ begin retur 1; end $$",
                r#"failed: Invalid statement: syntax error at or near "retur""#,
            ),
            // libpg_query compiles a type it doesn't know after replacing it, see `PlpgsqlCompiled::of`.
            (
                "create procedure p(x my_type[]) language plpgsql as $$ begin end $$",
                "parsed",
            ),
            (
                "create function f(u auth.users) returns void language plpgsql as $$ begin u.id := 1; end $$",
                "parsed",
            ),
            (
                "create function f(u auth.users[]) returns void language plpgsql as $$ begin u.id := 1; end $$",
                "failed without a catalog: Invalid statement: Not implemented (LookupExplicitNamespace only supports pg_catalog and public)",
            ),
        ] {
            let checked = PlpgsqlOutcome::of(sql).expect(sql);
            assert_eq!(checked.to_string(), outcome, "{sql}");
        }
    }

    #[test]
    fn skips_other_statements() {
        for sql in [
            "select 1",
            "create function f() returns int language sql as 'select 1'",
            "create function f() returns int language 'PLPGSQL' as 'begin return 1; end'",
            "do language plpython3u $$ pass $$",
            "create function f() returns int language plpgsql begin atomic select 1; end",
            "select 1; do $$ begin end $$",
            "do $$ begin retur 1; end $$ garbage",
        ] {
            assert!(PlpgsqlOutcome::of(sql).is_none(), "{sql}");
        }
    }
}
