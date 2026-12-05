use crate::protobuf::{PLpgSqlExpr, PLpgSqlStmt, p_lpg_sql_stmt::Node};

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
        let Some(Node::StmtPerform(perform)) = &self.node else {
            return false;
        };
        let Some(query) = perform.expr.as_ref().map(|expr| expr.query.as_str()) else {
            return false;
        };
        // A pragma is a short call or string, so most queries are told apart without a parse.
        if !query.to_ascii_lowercase().contains("pragma") {
            return false;
        }
        matches!(
            crate::parse(query).ok().and_then(|parsed| parsed.into_root()),
            Some(crate::NodeEnum::SelectStmt(select)) if select.is_plpgsql_check_pragma(true)
        )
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
