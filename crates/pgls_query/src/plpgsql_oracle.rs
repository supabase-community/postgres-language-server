//! The oracle of [`parse_plpgsql`] over real-world SQL, for Postgres' regression suites
//! (`pgls_postgres_regress`) and the corpus check of `pgls_cli`.

use std::fmt;

use crate::protobuf::{DefElem, PLpgSqlFunction, p_lpg_sql_datum, p_lpg_sql_stmt::Node};
use crate::{Error, NodeEnum, parse, parse_plpgsql};

/// How [`parse_plpgsql`] reads a PL/pgSQL function or `DO` block.
#[derive(Debug)]
pub enum PlpgsqlOutcome {
    /// It parses, and the tree fits the body: every line is one of the body, and the walks of
    /// [`PLpgSqlFunction`] and [`PLpgSqlStmt`] agree.
    Parsed,
    /// It fails with an error that the workspace doesn't report, because the function may be
    /// valid, see [`Error::is_false_positive_without_catalog`].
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
    /// How [`parse_plpgsql`] reads `statement`, if it is one `CREATE FUNCTION` or
    /// `CREATE PROCEDURE` in `LANGUAGE plpgsql` with a string body, or one `DO` block in
    /// PL/pgSQL. `None` for any other statement, and for one that doesn't parse as SQL. Like
    /// libpg_query and Postgres, the language name is compared case-sensitively, after the grammar
    /// downcased it.
    pub fn of(statement: &str) -> Option<Self> {
        let parsed = parse(statement).ok()?;
        let body = match parsed.root()? {
            NodeEnum::CreateFunctionStmt(create_fn) => {
                if create_fn.option_value("language") != Some("plpgsql") {
                    return None;
                }
                create_fn.option_value("as")?
            }
            NodeEnum::DoStmt(do_stmt) => {
                let option = |name| DefElem::find(&do_stmt.args, name)?.arg.as_deref();
                let language = option("language").map(|arg| arg.string_value());
                if language.is_some_and(|language| language != Some("plpgsql")) {
                    return None;
                }
                option("as")?.string_value()?
            }
            _ => return None,
        };
        let result = match parse_plpgsql(statement) {
            Ok(result) => result,
            Err(error) if error.is_false_positive_without_catalog() => {
                return Some(PlpgsqlOutcome::FailedWithoutCatalog(error));
            }
            Err(error) => return Some(PlpgsqlOutcome::Failed(error)),
        };
        let Some(function) = result.function() else {
            return Some(PlpgsqlOutcome::BadTree(format!(
                "{} functions",
                result.functions().len()
            )));
        };
        Some(match function.tree_problem(body) {
            Some(problem) => PlpgsqlOutcome::BadTree(problem),
            None => PlpgsqlOutcome::Parsed,
        })
    }
}

impl PLpgSqlFunction {
    /// Why the tree doesn't fit `body`, the body it was compiled from, if it doesn't.
    fn tree_problem(&self, body: &str) -> Option<String> {
        let Some(action) = &self.action else {
            return Some("no body".to_owned());
        };
        // Lines are counted from the line of the opening `$$`. PL/pgSQL's own statements and
        // variables, like the `RETURN` it adds at the end and `found`, are on line 0, and the row
        // of the `OUT` parameters on line -1 ([`build_row_from_vars`]).
        //
        // [`build_row_from_vars`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1846
        let lines = body.split('\n').count();
        if let Some(lineno) = self
            .linenos(action.lineno)
            .find(|&lineno| lineno < -1 || usize::try_from(lineno).is_ok_and(|x| x > lines))
        {
            return Some(format!("line {lineno} of a body of {lines} lines"));
        }
        if let Some(expr) = self.expressions().find(|expr| expr.query.trim().is_empty()) {
            return Some(format!("an empty expression: {expr:?}"));
        }
        for statement in self.statements() {
            let Some(dynamic) = statement.dynamic_query() else {
                continue;
            };
            if !statement
                .expressions()
                .into_iter()
                .any(|expr| std::ptr::eq(expr, dynamic))
            {
                return Some(format!(
                    "the dynamic query `{}` on line {} isn't an expression of its statement",
                    dynamic.query,
                    statement.lineno()
                ));
            }
        }
        None
    }

    /// The lines of the function's block, given as `block`, its statements, their branches and
    /// exception handlers, and its variables.
    fn linenos(&self, block: i32) -> impl Iterator<Item = i32> {
        let statements = self.statements().flat_map(|statement| {
            let mut linenos = vec![statement.lineno()];
            match &statement.node {
                Some(Node::StmtBlock(block)) => linenos.extend(
                    block
                        .exceptions
                        .iter()
                        .flat_map(|exceptions| &exceptions.exc_list)
                        .map(|handler| handler.lineno),
                ),
                Some(Node::StmtIf(stmt)) => {
                    linenos.extend(stmt.elsif_list.iter().map(|elsif| elsif.lineno))
                }
                Some(Node::StmtCase(stmt)) => {
                    linenos.extend(stmt.case_when_list.iter().map(|when| when.lineno))
                }
                _ => {}
            }
            linenos
        });
        let handlers = self
            .action
            .iter()
            .flat_map(|action| &action.exceptions)
            .flat_map(|exceptions| &exceptions.exc_list)
            .map(|handler| handler.lineno);
        let datums = self.datums.iter().filter_map(|datum| match &datum.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => Some(var.lineno),
            Some(p_lpg_sql_datum::Node::Row(row)) => Some(row.lineno),
            Some(p_lpg_sql_datum::Node::Rec(rec)) => Some(rec.lineno),
            Some(p_lpg_sql_datum::Node::Recfield(_)) | None => None,
        });
        std::iter::once(block)
            .chain(handlers)
            .chain(statements)
            .chain(datums)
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
            (
                "create procedure p(x my_type[]) language plpgsql as $$ begin end $$",
                "failed without a catalog: Invalid statement: PL/pgSQL functions cannot accept type _record",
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
