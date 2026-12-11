use crate::FoldedConstant;
use crate::protobuf::{
    PLpgSqlExpr, PLpgSqlStmt, PLpgSqlStmtFori, PLpgSqlStmtRaise, PLpgSqlStmtWhile,
    p_lpg_sql_stmt::Node,
};

impl PLpgSqlStmt {
    /// The label that this block or loop declares, like `outer` in `<<outer>> LOOP`. `None` for
    /// a statement without one, and for the statements that can't have one; the label of `EXIT`
    /// and `CONTINUE` names another statement's.
    pub fn label(&self) -> Option<&str> {
        let label = match self.node.as_ref()? {
            Node::StmtBlock(stmt) => &stmt.label,
            Node::StmtLoop(stmt) => &stmt.label,
            Node::StmtWhile(stmt) => &stmt.label,
            Node::StmtFori(stmt) => &stmt.label,
            Node::StmtFors(stmt) => &stmt.label,
            Node::StmtForc(stmt) => &stmt.label,
            Node::StmtForeachA(stmt) => &stmt.label,
            Node::StmtDynfors(stmt) => &stmt.label,
            _ => return None,
        };
        (!label.is_empty()).then_some(label.as_str())
    }

    /// The statements directly nested in this one, in source order.
    pub fn children(&self) -> Vec<&PLpgSqlStmt> {
        match &self.node {
            Some(Node::StmtBlock(block)) => {
                let handlers = block.exceptions.iter().flat_map(|block| &block.exc_list);
                block
                    .body
                    .iter()
                    .chain(handlers.flat_map(|handler| &handler.action))
                    .collect()
            }
            Some(Node::StmtIf(stmt)) => stmt
                .then_body
                .iter()
                .chain(stmt.elsif_list.iter().flat_map(|elsif| &elsif.stmts))
                .chain(&stmt.else_body)
                .collect(),
            Some(Node::StmtCase(stmt)) => stmt
                .case_when_list
                .iter()
                .flat_map(|when| &when.stmts)
                .chain(&stmt.else_stmts)
                .collect(),
            Some(Node::StmtLoop(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtWhile(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtFori(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtFors(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtForc(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtForeachA(stmt)) => stmt.body.iter().collect(),
            Some(Node::StmtDynfors(stmt)) => stmt.body.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Whether the statement has a body of statements that ends with an `END`, like an `IF`, a
    /// `CASE`, a loop or a block, even if its lists of statements are empty.
    pub fn has_body(&self) -> bool {
        matches!(
            self.node,
            Some(
                Node::StmtBlock(_)
                    | Node::StmtIf(_)
                    | Node::StmtCase(_)
                    | Node::StmtLoop(_)
                    | Node::StmtWhile(_)
                    | Node::StmtFori(_)
                    | Node::StmtFors(_)
                    | Node::StmtForc(_)
                    | Node::StmtForeachA(_)
                    | Node::StmtDynfors(_)
            )
        )
    }

    /// The expressions of this statement, not those of the statements nested in it.
    pub fn expressions(&self) -> Vec<&PLpgSqlExpr> {
        let Some(node) = &self.node else {
            return Vec::new();
        };
        let (exprs, lists): (Vec<&Option<PLpgSqlExpr>>, Vec<&Vec<PLpgSqlExpr>>) = match node {
            Node::StmtBlock(_)
            | Node::StmtLoop(_)
            | Node::StmtGetdiag(_)
            | Node::StmtClose(_)
            | Node::StmtCommit(_)
            | Node::StmtRollback(_) => (vec![], vec![]),
            Node::StmtAssign(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtIf(stmt) => {
                let mut exprs = vec![&stmt.cond];
                exprs.extend(stmt.elsif_list.iter().map(|elsif| &elsif.cond));
                (exprs, vec![])
            }
            Node::StmtCase(stmt) => {
                let mut exprs = vec![&stmt.t_expr];
                exprs.extend(stmt.case_when_list.iter().map(|when| &when.expr));
                (exprs, vec![])
            }
            Node::StmtWhile(stmt) => (vec![&stmt.cond], vec![]),
            Node::StmtFori(stmt) => (vec![&stmt.lower, &stmt.upper, &stmt.step], vec![]),
            Node::StmtFors(stmt) => (vec![&stmt.query], vec![]),
            Node::StmtForc(stmt) => (vec![&stmt.argquery], vec![]),
            Node::StmtForeachA(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtExit(stmt) => (vec![&stmt.cond], vec![]),
            Node::StmtReturn(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtReturnNext(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtReturnQuery(stmt) => (vec![&stmt.query, &stmt.dynquery], vec![&stmt.params]),
            Node::StmtRaise(stmt) => (
                stmt.options.iter().map(|option| &option.expr).collect(),
                vec![&stmt.params],
            ),
            Node::StmtAssert(stmt) => (vec![&stmt.cond, &stmt.message], vec![]),
            Node::StmtExecsql(stmt) => (vec![&stmt.sqlstmt], vec![]),
            Node::StmtDynexecute(stmt) => (vec![&stmt.query], vec![&stmt.params]),
            Node::StmtDynfors(stmt) => (vec![&stmt.query], vec![&stmt.params]),
            Node::StmtOpen(stmt) => (
                vec![&stmt.argquery, &stmt.query, &stmt.dynquery],
                vec![&stmt.params],
            ),
            Node::StmtFetch(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtPerform(stmt) => (vec![&stmt.expr], vec![]),
            Node::StmtCall(stmt) => (vec![&stmt.expr], vec![]),
        };
        exprs
            .into_iter()
            .flatten()
            .chain(lists.into_iter().flatten())
            .collect()
    }

    /// The line of the statement, counted from the line of the opening `$$`. 0 for a statement
    /// that PL/pgSQL adds, like the `RETURN` at the end of a function.
    pub fn lineno(&self) -> i32 {
        let Some(node) = &self.node else {
            return 0;
        };
        match node {
            Node::StmtBlock(stmt) => stmt.lineno,
            Node::StmtAssign(stmt) => stmt.lineno,
            Node::StmtIf(stmt) => stmt.lineno,
            Node::StmtCase(stmt) => stmt.lineno,
            Node::StmtLoop(stmt) => stmt.lineno,
            Node::StmtWhile(stmt) => stmt.lineno,
            Node::StmtFori(stmt) => stmt.lineno,
            Node::StmtFors(stmt) => stmt.lineno,
            Node::StmtForc(stmt) => stmt.lineno,
            Node::StmtForeachA(stmt) => stmt.lineno,
            Node::StmtExit(stmt) => stmt.lineno,
            Node::StmtReturn(stmt) => stmt.lineno,
            Node::StmtReturnNext(stmt) => stmt.lineno,
            Node::StmtReturnQuery(stmt) => stmt.lineno,
            Node::StmtRaise(stmt) => stmt.lineno,
            Node::StmtAssert(stmt) => stmt.lineno,
            Node::StmtExecsql(stmt) => stmt.lineno,
            Node::StmtDynexecute(stmt) => stmt.lineno,
            Node::StmtDynfors(stmt) => stmt.lineno,
            Node::StmtGetdiag(stmt) => stmt.lineno,
            Node::StmtOpen(stmt) => stmt.lineno,
            Node::StmtFetch(stmt) => stmt.lineno,
            Node::StmtClose(stmt) => stmt.lineno,
            Node::StmtPerform(stmt) => stmt.lineno,
            Node::StmtCall(stmt) => stmt.lineno,
            Node::StmtCommit(stmt) => stmt.lineno,
            Node::StmtRollback(stmt) => stmt.lineno,
        }
    }

    /// The SQL statement that this statement runs, if the body has its text: the statement of a
    /// SQL statement, the `SELECT` of `PERFORM`, the query of `FOR ... IN`, `RETURN QUERY` and
    /// `OPEN ... FOR`, and the `CALL` or `DO` of `CALL` and `DO`. Not the statements of
    /// [`Self::dynamic_query`], which are only known when they run.
    pub fn query(&self) -> Option<&PLpgSqlExpr> {
        match self.node.as_ref()? {
            Node::StmtExecsql(stmt) => stmt.sqlstmt.as_ref(),
            Node::StmtPerform(stmt) => stmt.expr.as_ref(),
            Node::StmtFors(stmt) => stmt.query.as_ref(),
            Node::StmtReturnQuery(stmt) => stmt.query.as_ref(),
            Node::StmtOpen(stmt) => stmt.query.as_ref(),
            Node::StmtCall(stmt) => stmt.expr.as_ref(),
            _ => None,
        }
    }

    /// The arguments of the cursor that an `OPEN` or `FOR` over a bound cursor passes, like
    /// `1, 'a'` of `OPEN c(1, 'a')`. PL/pgSQL writes them as the select list of an expression,
    /// with a label for each named argument ([`read_cursor_args`]), and runs it as a query.
    ///
    /// [`read_cursor_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
    pub fn cursor_arguments(&self) -> Option<&PLpgSqlExpr> {
        match self.node.as_ref()? {
            Node::StmtOpen(stmt) => stmt.argquery.as_ref(),
            Node::StmtForc(stmt) => stmt.argquery.as_ref(),
            _ => None,
        }
    }

    /// The expression whose value is the SQL statement that this statement runs, if it runs
    /// dynamic SQL: `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and
    /// `OPEN ... FOR EXECUTE`.
    pub fn dynamic_query(&self) -> Option<&PLpgSqlExpr> {
        match self.node.as_ref()? {
            Node::StmtDynexecute(stmt) => stmt.query.as_ref(),
            Node::StmtDynfors(stmt) => stmt.query.as_ref(),
            Node::StmtReturnQuery(stmt) => stmt.dynquery.as_ref(),
            Node::StmtOpen(stmt) => stmt.dynquery.as_ref(),
            _ => None,
        }
    }

    /// The variables that the statement assigns, as indices into
    /// [`PLpgSqlFunction::datums`](crate::protobuf::PLpgSqlFunction::datums): the target of an
    /// assignment, of `INTO` and of `FETCH`, the variable of a `FOR` or `FOREACH` loop, the
    /// targets of `GET DIAGNOSTICS`, the cursor variable of `OPEN`, and the row of the variables
    /// that `CALL` passes to `OUT` parameters. A target may be a row of variables, like that of
    /// `INTO a, b`, or a field of a record.
    pub fn targets(&self) -> Vec<usize> {
        let Some(node) = &self.node else {
            return Vec::new();
        };
        // libpg_query writes -1 for a target that the statement doesn't have, like the `INTO` of a
        // statement without one.
        let dnos = match node {
            Node::StmtAssign(stmt) => vec![stmt.varno],
            Node::StmtFori(stmt) => vec![stmt.var_dno],
            Node::StmtFors(stmt) => vec![stmt.var_dno],
            Node::StmtForc(stmt) => vec![stmt.var_dno],
            Node::StmtDynfors(stmt) => vec![stmt.var_dno],
            Node::StmtForeachA(stmt) => vec![stmt.varno],
            Node::StmtExecsql(stmt) => vec![stmt.target_dno],
            Node::StmtDynexecute(stmt) => vec![stmt.target_dno],
            Node::StmtFetch(stmt) => vec![stmt.target_dno],
            Node::StmtCall(stmt) => vec![stmt.target_dno],
            Node::StmtOpen(stmt) => vec![stmt.curvar],
            Node::StmtGetdiag(stmt) => stmt.diag_items.iter().map(|item| item.target).collect(),
            _ => Vec::new(),
        };
        dnos.into_iter()
            .filter_map(|dno| usize::try_from(dno).ok())
            .collect()
    }

    /// The variables that the statement reads without naming them in an expression, as indices
    /// into [`PLpgSqlFunction::datums`](crate::protobuf::PLpgSqlFunction::datums): the variable of
    /// `RETURN x` and `RETURN NEXT x`, which PL/pgSQL compiles without an expression, also the row
    /// of the `OUT` parameters that a `RETURN` without a value returns ([`make_return_stmt`]),
    /// and the cursor of `FETCH`, `MOVE`, `CLOSE` and of a `FOR` loop over a cursor.
    ///
    /// [`make_return_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3355
    pub fn variables_read(&self) -> Vec<usize> {
        let dno = match self.node.as_ref() {
            Some(Node::StmtReturn(stmt)) => stmt.retvarno,
            Some(Node::StmtReturnNext(stmt)) => stmt.retvarno,
            Some(Node::StmtFetch(stmt)) => stmt.curvar,
            Some(Node::StmtClose(stmt)) => stmt.curvar,
            Some(Node::StmtForc(stmt)) => stmt.curvar,
            _ => return Vec::new(),
        };
        usize::try_from(dno).ok().into_iter().collect()
    }

    /// The values of the `USING` clause of a statement that runs dynamic SQL, see
    /// [`Self::dynamic_query`], which the SQL reads as `$1`, `$2` and so on. Empty for other
    /// statements.
    pub fn dynamic_parameters(&self) -> &[PLpgSqlExpr] {
        match self.node.as_ref() {
            Some(Node::StmtDynexecute(stmt)) => &stmt.params,
            Some(Node::StmtDynfors(stmt)) => &stmt.params,
            Some(Node::StmtReturnQuery(stmt)) => &stmt.params,
            Some(Node::StmtOpen(stmt)) => &stmt.params,
            _ => &[],
        }
    }

    /// The numbers of the `$n` parameters that the dynamic SQL of the statement reads, sorted and
    /// without repeats, if its query is a string constant ([`PLpgSqlExpr::string_constant`]) that
    /// parses. `None` for other statements, and if the `$n` of a statement of the SQL aren't the
    /// values of the `USING` clause, see [`NodeEnum::passed_parameters`].
    ///
    /// Cost: a scan and two parses of the query, and a walk over the parsed SQL.
    ///
    /// [`NodeEnum::passed_parameters`]: crate::NodeEnum::passed_parameters
    pub fn dynamic_sql_parameters(&self) -> Option<Vec<i32>> {
        let sql = self.dynamic_query()?.string_constant()?;
        let parsed = crate::parse(&sql).ok()?;
        let mut numbers = Vec::new();
        for stmt in parsed.stmts() {
            numbers.extend(
                stmt.passed_parameters()?
                    .into_iter()
                    .map(|param| param.number),
            );
        }
        numbers.sort_unstable();
        numbers.dedup();
        Some(numbers)
    }

    /// Whether the statement is a `PERFORM` of a pragma of the plpgsql_check extension, like
    /// `PERFORM plpgsql_check_pragma('disable:check')` or `PERFORM 'PRAGMA:disable:check'`, see
    /// [`SelectStmt::is_plpgsql_check_pragma`](crate::protobuf::SelectStmt::is_plpgsql_check_pragma).
    ///
    /// Cost: parsing the query of a `PERFORM` that mentions `pragma`.
    pub fn is_plpgsql_check_pragma(&self) -> bool {
        self.plpgsql_check_pragmas().is_some()
    }

    /// The pragmas of plpgsql_check that the statement gives, if it is a `PERFORM` of a pragma,
    /// see [`PLpgSqlExpr::plpgsql_check_pragmas`].
    ///
    /// Cost: parsing the query of a `PERFORM` that mentions `pragma`.
    pub fn plpgsql_check_pragmas(&self) -> Option<Vec<String>> {
        let Some(Node::StmtPerform(perform)) = &self.node else {
            return None;
        };
        perform.expr.as_ref()?.plpgsql_check_pragmas(true)
    }
}

impl PLpgSqlStmtRaise {
    /// The level of a `RAISE EXCEPTION`, `ERROR` ([`elog.h`]).
    ///
    /// [`elog.h`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/utils/elog.h#L52
    const ERROR_LEVEL: i32 = 21;

    /// Whether the `RAISE` raises an error: its level is `EXCEPTION`. The other levels only
    /// report a message.
    pub fn raises_error(&self) -> bool {
        self.elog_level >= Self::ERROR_LEVEL
    }
}

impl PLpgSqlStmtWhile {
    /// The value of the condition if it is a constant, see [`PLpgSqlExpr::constant_condition`]:
    /// with `true` the loop only ends by an `EXIT`, like a `LOOP`, and with `false` or `NULL` it
    /// never runs its body ([`exec_stmt_while`]).
    ///
    /// Cost: a parse of the condition.
    ///
    /// [`exec_stmt_while`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2665
    pub fn constant_condition(&self) -> Option<bool> {
        self.cond.as_ref()?.constant_condition()
    }
}

/// Whether an integer `FOR` loop runs its body, see [`PLpgSqlStmtFori::runs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForiRuns {
    /// At least once, unless its `BY` value raises an error.
    Body,
    /// Never: its bounds skip it.
    Never,
    /// Never: the loop raises an error.
    Raises,
}

impl PLpgSqlStmtFori {
    /// Whether the loop runs its body, if its bounds are constants, see
    /// [`PLpgSqlExpr::constant`]. Postgres converts each bound to the loop's `integer`, so a
    /// bound that is `NULL` or out of the range of `integer`, or a cast that raises an error,
    /// raises an error, and otherwise the loop runs its body if the lower bound is at most the
    /// upper one, or with `REVERSE` at least ([`exec_stmt_fori`]). `None` for other bounds.
    ///
    /// Cost: a parse of each bound.
    ///
    /// [`exec_stmt_fori`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2696
    pub fn runs(&self) -> Option<ForiRuns> {
        // `Err` for a bound that raises an error.
        let bound = |bound: Option<&PLpgSqlExpr>| match bound?.constant()? {
            FoldedConstant::Integer(value) => Some(i32::try_from(value).map_err(|_| ())),
            FoldedConstant::Null | FoldedConstant::OutOfRange => Some(Err(())),
            _ => None,
        };
        // Postgres converts the lower bound first, but an error of either is certain.
        match (bound(self.lower.as_ref()), bound(self.upper.as_ref())) {
            (Some(Err(())), _) | (_, Some(Err(()))) => Some(ForiRuns::Raises),
            (Some(Ok(lower)), Some(Ok(upper))) => {
                let runs = if self.reverse != 0 {
                    lower >= upper
                } else {
                    lower <= upper
                };
                Some(if runs {
                    ForiRuns::Body
                } else {
                    ForiRuns::Never
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::parse_plpgsql;

    #[test]
    fn parameters_of_dynamic_sql() {
        let result = parse_plpgsql(
            "create function f(a int, t text) returns setof int language plpgsql as $f$
            declare r record; c refcursor;
            begin
              execute 'select $2, $1, $2' using a, t;
              for r in execute 'select 1' loop end loop;
              return query execute 'select $1; select $3' using a;
              open c for execute 'select $1' using a;
              execute 'prepare p as select $1';
              execute 'select ' || t using a;
              execute 'select (' into r;
              return query select a;
            end $f$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let parameters: Vec<_> = function
            .statements()
            .filter(|stmt| stmt.dynamic_query().is_some())
            .map(|stmt| {
                (
                    stmt.dynamic_sql_parameters(),
                    stmt.dynamic_parameters().len(),
                )
            })
            .collect();
        assert_eq!(
            parameters,
            [
                (Some(vec![1, 2]), 2),
                (Some(vec![]), 0),
                (Some(vec![1, 3]), 1),
                (Some(vec![1]), 1),
                (None, 0),
                (None, 1),
                (None, 0),
            ]
        );
    }
}
