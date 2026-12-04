//! The round trip of a formatted PL/pgSQL body: the function compiled from the formatted body
//! has to be the one compiled from the body as written, but for where things are.

use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, PLpgSqlStmtBlock, p_lpg_sql_datum,
    p_lpg_sql_stmt::Node,
};

use super::expr::{ExprSql, NormalizedExpr};

/// A function as the round trip compares it: without the lines of its statements and
/// variables, and with each of its expressions as its normalized SQL, see
/// [`ExprSql::normalized`], in the order of [`PLpgSqlFunction::expressions`].
#[derive(Debug, PartialEq)]
pub(crate) struct NormalizedFunction {
    function: PLpgSqlFunction,
    expressions: Vec<NormalizedExpr>,
}

impl NormalizedFunction {
    pub(crate) fn of(function: &PLpgSqlFunction) -> Self {
        let expressions = function
            .expressions()
            .map(|expr| ExprSql::of(expr).normalized())
            .collect();
        let mut function = function.clone();
        Self::strip_function(&mut function);
        Self {
            function,
            expressions,
        }
    }

    /// Zeroes the lines and the statement numbers, which depend on the layout, and empties the
    /// expressions, which `expressions` compares. Walks the statements with a stack: their
    /// number is at most `nstatements`, which the caller bounds.
    fn strip_function(function: &mut PLpgSqlFunction) {
        for datum in &mut function.datums {
            match &mut datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) => {
                    var.lineno = 0;
                    Self::strip_expr(&mut var.default_val);
                    Self::strip_expr(&mut var.cursor_explicit_expr);
                }
                Some(p_lpg_sql_datum::Node::Row(row)) => {
                    row.lineno = 0;
                    Self::strip_expr(&mut row.default_val);
                }
                Some(p_lpg_sql_datum::Node::Rec(rec)) => {
                    rec.lineno = 0;
                    Self::strip_expr(&mut rec.default_val);
                }
                Some(p_lpg_sql_datum::Node::Recfield(_)) | None => {}
            }
        }
        let mut stack = Vec::new();
        if let Some(action) = &mut function.action {
            Self::strip_block(action, &mut stack);
        }
        while let Some(stmt) = stack.pop() {
            Self::strip_stmt(stmt, &mut stack);
        }
    }

    fn strip_block<'a>(block: &'a mut PLpgSqlStmtBlock, stack: &mut Vec<&'a mut PLpgSqlStmt>) {
        block.lineno = 0;
        block.stmtid = 0;
        stack.extend(&mut block.body);
        if let Some(exceptions) = &mut block.exceptions {
            for handler in &mut exceptions.exc_list {
                handler.lineno = 0;
                stack.extend(&mut handler.action);
            }
        }
    }

    /// Strips a statement and pushes the statements nested in it.
    fn strip_stmt<'a>(stmt: &'a mut PLpgSqlStmt, stack: &mut Vec<&'a mut PLpgSqlStmt>) {
        macro_rules! position {
            ($stmt:expr) => {{
                $stmt.lineno = 0;
                $stmt.stmtid = 0;
            }};
        }
        let Some(node) = &mut stmt.node else {
            return;
        };
        match node {
            Node::StmtBlock(block) => Self::strip_block(block, stack),
            Node::StmtAssign(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtIf(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.cond);
                stack.extend(&mut stmt.then_body);
                for elsif in &mut stmt.elsif_list {
                    elsif.lineno = 0;
                    Self::strip_expr(&mut elsif.cond);
                    stack.extend(&mut elsif.stmts);
                }
                stack.extend(&mut stmt.else_body);
            }
            Node::StmtCase(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.t_expr);
                for when in &mut stmt.case_when_list {
                    when.lineno = 0;
                    Self::strip_expr(&mut when.expr);
                    stack.extend(&mut when.stmts);
                }
                stack.extend(&mut stmt.else_stmts);
            }
            Node::StmtLoop(stmt) => {
                position!(stmt);
                stack.extend(&mut stmt.body);
            }
            Node::StmtWhile(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.cond);
                stack.extend(&mut stmt.body);
            }
            Node::StmtFori(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.lower);
                Self::strip_expr(&mut stmt.upper);
                Self::strip_expr(&mut stmt.step);
                stack.extend(&mut stmt.body);
            }
            Node::StmtFors(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.query);
                stack.extend(&mut stmt.body);
            }
            Node::StmtForc(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.argquery);
                stack.extend(&mut stmt.body);
            }
            Node::StmtForeachA(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
                stack.extend(&mut stmt.body);
            }
            Node::StmtDynfors(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.query);
                Self::strip_exprs(&mut stmt.params);
                stack.extend(&mut stmt.body);
            }
            Node::StmtExit(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.cond);
            }
            Node::StmtReturn(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtReturnNext(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtReturnQuery(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.query);
                Self::strip_expr(&mut stmt.dynquery);
                Self::strip_exprs(&mut stmt.params);
            }
            Node::StmtRaise(stmt) => {
                position!(stmt);
                Self::strip_exprs(&mut stmt.params);
                for option in &mut stmt.options {
                    Self::strip_expr(&mut option.expr);
                }
            }
            Node::StmtAssert(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.cond);
                Self::strip_expr(&mut stmt.message);
            }
            Node::StmtExecsql(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.sqlstmt);
            }
            Node::StmtDynexecute(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.query);
                Self::strip_exprs(&mut stmt.params);
            }
            Node::StmtGetdiag(stmt) => position!(stmt),
            Node::StmtOpen(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.argquery);
                Self::strip_expr(&mut stmt.query);
                Self::strip_expr(&mut stmt.dynquery);
                Self::strip_exprs(&mut stmt.params);
            }
            Node::StmtFetch(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtClose(stmt) => position!(stmt),
            Node::StmtPerform(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtCall(stmt) => {
                position!(stmt);
                Self::strip_expr(&mut stmt.expr);
            }
            Node::StmtCommit(stmt) => position!(stmt),
            Node::StmtRollback(stmt) => position!(stmt),
        }
    }

    fn strip_expr(expr: &mut Option<PLpgSqlExpr>) {
        if let Some(expr) = expr {
            expr.query.clear();
        }
    }

    fn strip_exprs(exprs: &mut [PLpgSqlExpr]) {
        for expr in exprs {
            expr.query.clear();
        }
    }
}
