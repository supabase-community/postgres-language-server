use std::collections::HashSet;

use crate::protobuf::{PLpgSqlDatum, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, p_lpg_sql_datum};

impl PLpgSqlFunction {
    /// The statements of the function's body, depth first in source order, nested ones
    /// included: those of blocks, branches, loops and exception handlers.
    pub fn statements(&self) -> impl Iterator<Item = &PLpgSqlStmt> {
        let mut stack: Vec<&PLpgSqlStmt> = Vec::new();
        if let Some(action) = &self.action {
            let handlers = action.exceptions.iter().flat_map(|block| &block.exc_list);
            stack.extend(handlers.flat_map(|handler| &handler.action).rev());
            stack.extend(action.body.iter().rev());
        }
        std::iter::from_fn(move || {
            let stmt = stack.pop()?;
            let mut children = stmt.children();
            children.reverse();
            stack.extend(children);
            Some(stmt)
        })
    }

    /// The variables that are arguments of a cursor, which the cursor's declaration declares, by
    /// their number.
    pub fn cursor_arguments(&self) -> HashSet<i32> {
        self.datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) if var.cursor_explicit_argrow >= 0 => {
                    usize::try_from(var.cursor_explicit_argrow).ok()
                }
                _ => None,
            })
            .filter_map(|argrow| match &self.datums.get(argrow)?.node {
                Some(p_lpg_sql_datum::Node::Row(row)) => Some(row),
                _ => None,
            })
            .flat_map(|row| row.fields.iter().map(|field| field.varno))
            .collect()
    }

    /// The expressions of the function: the defaults and cursor queries of its variables, and
    /// those of [`Self::statements`].
    pub fn expressions(&self) -> impl Iterator<Item = &PLpgSqlExpr> {
        self.datums
            .iter()
            .flat_map(PLpgSqlDatum::expressions)
            .chain(self.statements().flat_map(PLpgSqlStmt::expressions))
    }

    /// The datums that the target `dno` of an `INTO`, a `FETCH` or a query loop assigns to, in
    /// source order: the fields of a row, which PL/pgSQL makes of a list of variables
    /// ([`read_into_scalar_list`], [`make_scalar_list1`]), and the datum itself otherwise. Empty
    /// for a `dno` that isn't one.
    ///
    /// [`read_into_scalar_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3650
    /// [`make_scalar_list1`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3731
    pub fn target_datums(&self, dno: i32) -> Vec<usize> {
        let Some(datum) = usize::try_from(dno)
            .ok()
            .and_then(|dno| self.datums.get(dno).map(|datum| (dno, datum)))
        else {
            return Vec::new();
        };
        match &datum.1.node {
            Some(p_lpg_sql_datum::Node::Row(row)) => row
                .fields
                .iter()
                .filter_map(|field| usize::try_from(field.varno).ok())
                .collect(),
            _ => vec![datum.0],
        }
    }
}

#[cfg(feature = "testing")]
impl PLpgSqlFunction {
    /// Why the tree doesn't fit `body`, the body it was compiled from, if it doesn't: a line
    /// that isn't one of the body, an empty expression, or a dynamic query that isn't one of its
    /// statement's expressions. The oracle of the regression, corpus and fuzz tests.
    pub fn tree_problem(&self, body: &str) -> Option<String> {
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
        use crate::protobuf::p_lpg_sql_stmt::Node;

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
        let datums = self.datums.iter().filter_map(PLpgSqlDatum::lineno);
        std::iter::once(block)
            .chain(handlers)
            .chain(statements)
            .chain(datums)
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    #[test]
    fn tree_fits_its_body() {
        let sql = "create function f(a int, out b int) language plpgsql as $$
            declare x int := a;
            begin
              if x > 0 then b := x; elsif x < 0 then b := -x; end if;
              execute 'select 1';
            exception when others then b := null;
            end $$";
        let result = crate::parse_plpgsql(sql).unwrap();
        let function = result.function().unwrap();
        let body = sql.split("$$").nth(1).unwrap();
        assert_eq!(function.tree_problem(body), None);
        assert_eq!(
            function.tree_problem("begin end"),
            Some("line 3 of a body of 1 lines".to_owned())
        );
    }
}
