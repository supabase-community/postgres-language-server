//! The body of a PL/pgSQL function or `DO` block, from the tree of [`pgls_query::parse_plpgsql`]:
//! its blocks and statements, with their SQL through the emitters of the SQL nodes.
//!
//! The emitters recurse into nested statements. The depth is bounded: the tree comes from
//! libpg_query's protobuf output, which prost decodes with a recursion limit of 100 messages.

use std::collections::HashSet;

use pgls_query::protobuf::{
    FetchDirection, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlGetdiagKind, PLpgSqlRaiseOptionType,
    PLpgSqlStmt, PLpgSqlStmtBlock, PLpgSqlStmtFetch, Token, p_lpg_sql_datum,
    p_lpg_sql_stmt::Node as Stmt,
};

use super::prelude::*;
use crate::emitter::LayoutEvent;
use crate::plpgsql::{Declaration, Declarations, ExprSql, Word};

/// `FETCH_ALL`, the count of `FETCH ALL`: `LONG_MAX`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/nodes/parsenodes.h#L3425
const FETCH_ALL: i64 = i64::MAX;

/// `CURSOR_OPT_SCROLL` and `CURSOR_OPT_NO_SCROLL`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/nodes/parsenodes.h#L3381
const CURSOR_OPT_SCROLL: i32 = 0x0002;
const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;

/// The `elog_level`s of `RAISE`, with the word that sets each.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/utils/elog.h#L26
const RAISE_LEVELS: &[(i32, &str)] = &[
    (21, "EXCEPTION"),
    (19, "WARNING"),
    (18, "NOTICE"),
    (17, "INFO"),
    (15, "LOG"),
    (14, "DEBUG"),
];

/// `RAW_PARSE_PLPGSQL_EXPR`, the `parse_mode` of an expression.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/parser.h#L42
const RAW_PARSE_PLPGSQL_EXPR: i32 = 2;

/// The emitter of a body, with what its statements refer to: the variables of the function and
/// the declarations as written. Each method returns `None` for what it can't print, which leaves
/// the body as written.
pub(crate) struct PlpgsqlEmitter<'a> {
    function: &'a PLpgSqlFunction,
    declarations: &'a Declarations<'a>,
    cursor_arguments: HashSet<i32>,
}

impl<'a> PlpgsqlEmitter<'a> {
    pub(crate) fn new(function: &'a PLpgSqlFunction, declarations: &'a Declarations<'a>) -> Self {
        Self {
            function,
            declarations,
            cursor_arguments: Declarations::cursor_arguments(function),
        }
    }

    /// Emits the body: the block of the function, without the block and the `RETURN` that
    /// PL/pgSQL adds around and after it, which have no line.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
    pub(crate) fn emit_function(&self, e: &mut EventEmitter) -> Option<()> {
        let action = self.function.action.as_ref()?;
        let block = if action.lineno == 0 {
            match Self::written(&action.body).as_slice() {
                [
                    PLpgSqlStmt {
                        node: Some(Stmt::StmtBlock(block)),
                    },
                ] => block,
                _ => return None,
            }
        } else {
            action
        };
        self.emit_block(e, block)?;
        e.token(TokenKind::SEMICOLON);
        Some(())
    }

    /// The statements of `stmts` that are written, without the `RETURN` that PL/pgSQL adds,
    /// which has no line.
    fn written(stmts: &[PLpgSqlStmt]) -> Vec<&PLpgSqlStmt> {
        stmts.iter().filter(|stmt| stmt.lineno() != 0).collect()
    }

    fn emit_block(&self, e: &mut EventEmitter, block: &PLpgSqlStmtBlock) -> Option<()> {
        if !block.label.is_empty() {
            Self::emit_label(e, &block.label);
            e.line(LineType::Hard);
        }
        let declared: Vec<i32> = block
            .initvarnos
            .iter()
            .copied()
            .filter(|dno| !self.cursor_arguments.contains(dno))
            .collect();
        if !declared.is_empty() {
            emit_keyword(e, "DECLARE");
            e.indent_start();
            for dno in declared {
                e.line(LineType::Hard);
                self.emit_declaration(e, dno)?;
            }
            e.indent_end();
            e.line(LineType::Hard);
        }
        emit_keyword(e, "BEGIN");
        self.emit_stmts(e, &block.body)?;
        if let Some(exceptions) = &block.exceptions {
            e.line(LineType::Hard);
            emit_keyword(e, "EXCEPTION");
            e.indent_start();
            for handler in &exceptions.exc_list {
                e.line(LineType::Hard);
                e.group_start();
                emit_keyword(e, "WHEN");
                // A name that stands for several conditions has one for each.
                let mut previous: Option<&str> = None;
                for condition in &handler.conditions {
                    if previous == Some(condition.condname.as_str()) {
                        continue;
                    }
                    if previous.is_some() {
                        e.line(LineType::SoftOrSpace);
                        emit_keyword(e, "OR");
                    }
                    previous = Some(&condition.condname);
                    e.space();
                    Self::emit_condition(e, &condition.condname);
                }
                e.space();
                emit_keyword(e, "THEN");
                e.group_end();
                self.emit_stmts(e, &handler.action)?;
            }
            e.indent_end();
        }
        e.line(LineType::Hard);
        emit_keyword(e, "END");
        if !block.label.is_empty() {
            e.space();
            Self::emit_name(e, &block.label);
        }
        Some(())
    }

    /// Emits a condition of `RAISE` or `EXCEPTION WHEN`: a name, or `SQLSTATE '22012'`, which
    /// PL/pgSQL keeps as the code, five digits or capital letters, which no name is.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2400
    fn emit_condition(e: &mut EventEmitter, condname: &str) {
        let is_sqlstate = condname.len() == 5
            && condname
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase());
        if is_sqlstate {
            emit_keyword(e, "SQLSTATE");
            e.space();
            emit_single_quoted_str(e, condname);
        } else {
            Self::emit_name(e, condname);
        }
    }

    fn emit_declaration(&self, e: &mut EventEmitter, dno: i32) -> Option<()> {
        let declaration = self.declarations.get(dno)?;
        let datum = self.datum(dno)?;
        let (name, default) = match datum {
            p_lpg_sql_datum::Node::Var(var) => (&var.refname, var.default_val.as_ref()),
            p_lpg_sql_datum::Node::Rec(rec) => (&rec.refname, rec.default_val.as_ref()),
            _ => return None,
        };
        e.group_start();
        Self::emit_name(e, name);
        match declaration {
            Declaration::Variable {
                constant,
                datatype,
                collation,
                not_null,
                has_default: _,
            } => {
                if *constant {
                    e.space();
                    emit_keyword(e, "CONSTANT");
                }
                e.space();
                Self::emit_words(e, datatype, true);
                if !collation.is_empty() {
                    e.space();
                    emit_keyword(e, "COLLATE");
                    e.space();
                    Self::emit_words(e, collation, false);
                }
                if *not_null {
                    e.space();
                    emit_keywords(e, "NOT NULL");
                }
                if let Some(default) = default {
                    e.space();
                    Self::emit_assign_operator(e);
                    e.space();
                    Self::emit_expr(e, default);
                }
            }
            Declaration::Cursor { scroll, arguments } => {
                let p_lpg_sql_datum::Node::Var(var) = datum else {
                    return None;
                };
                for word in scroll {
                    e.space();
                    emit_keyword(e, word.text);
                }
                e.space();
                emit_keyword(e, "CURSOR");
                if !arguments.is_empty() {
                    e.space();
                    Self::emit_words(e, arguments, false);
                }
                e.space();
                emit_keyword(e, "FOR");
                e.indent_start();
                e.line(LineType::SoftOrSpace);
                Self::emit_expr(e, var.cursor_explicit_expr.as_ref()?);
                e.indent_end();
            }
        }
        e.group_end();
        e.token(TokenKind::SEMICOLON);
        Some(())
    }

    /// Emits tokens as written, with a space where the source has whitespace. With `type_case`,
    /// the unquoted words follow the type case.
    fn emit_words(e: &mut EventEmitter, words: &[Word<'_>], type_case: bool) {
        for (index, word) in words.iter().enumerate() {
            if index > 0 && word.space_before {
                e.space();
            }
            if type_case && word.folds_case {
                e.token(TokenKind::TYPE_IDENT(word.text.to_string()));
            } else {
                e.token(TokenKind::IDENT(word.text.to_string()));
            }
        }
    }

    /// Emits the statements of a block, a branch, a loop or a handler, each on its own line one
    /// level in. `NULL;` stands for none: PL/pgSQL drops the statement.
    fn emit_stmts(&self, e: &mut EventEmitter, stmts: &[PLpgSqlStmt]) -> Option<()> {
        e.indent_start();
        let written = Self::written(stmts);
        if written.is_empty() {
            e.line(LineType::Hard);
            emit_keyword(e, "NULL");
            e.token(TokenKind::SEMICOLON);
        }
        for stmt in written {
            e.line(LineType::Hard);
            self.emit_stmt(e, stmt)?;
        }
        e.indent_end();
        Some(())
    }

    /// Emits a statement and its `;`. A statement without statements of its own is a group, so
    /// that it breaks only when it doesn't fit. The `;` follows the group, where
    /// `isolate_semicolon` leaves it alone.
    fn emit_stmt(&self, e: &mut EventEmitter, stmt: &PLpgSqlStmt) -> Option<()> {
        let node = stmt.node.as_ref()?;
        let compound = matches!(
            node,
            Stmt::StmtBlock(_)
                | Stmt::StmtIf(_)
                | Stmt::StmtCase(_)
                | Stmt::StmtLoop(_)
                | Stmt::StmtWhile(_)
                | Stmt::StmtFori(_)
                | Stmt::StmtFors(_)
                | Stmt::StmtForc(_)
                | Stmt::StmtDynfors(_)
                | Stmt::StmtForeachA(_)
        );
        if compound {
            self.emit_compound_stmt(e, node)?;
        } else {
            e.group_start();
            self.emit_simple_stmt(e, node)?;
            e.group_end();
        }
        e.token(TokenKind::SEMICOLON);
        Some(())
    }

    /// Emits a statement with statements of its own: a block, a branch or a loop.
    fn emit_compound_stmt(&self, e: &mut EventEmitter, node: &Stmt) -> Option<()> {
        match node {
            Stmt::StmtBlock(block) => self.emit_block(e, block)?,
            Stmt::StmtIf(stmt) => {
                Self::emit_header(e, "IF", stmt.cond.as_ref(), "THEN")?;
                self.emit_stmts(e, &stmt.then_body)?;
                for elsif in &stmt.elsif_list {
                    e.line(LineType::Hard);
                    Self::emit_header(e, "ELSIF", elsif.cond.as_ref(), "THEN")?;
                    self.emit_stmts(e, &elsif.stmts)?;
                }
                if !stmt.else_body.is_empty() {
                    e.line(LineType::Hard);
                    emit_keyword(e, "ELSE");
                    self.emit_stmts(e, &stmt.else_body)?;
                }
                e.line(LineType::Hard);
                emit_keywords(e, "END IF");
            }
            Stmt::StmtCase(stmt) => {
                e.group_start();
                emit_keyword(e, "CASE");
                // With an operand, PL/pgSQL compares it with the values of each `WHEN` through a
                // variable it adds: `"__Case__Variable_3__" IN (1, 2)`.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4169
                let operand = match &stmt.t_expr {
                    Some(t_expr) => {
                        e.line(LineType::SoftOrSpace);
                        Self::emit_expr(e, t_expr);
                        match self.datum(stmt.t_varno)? {
                            p_lpg_sql_datum::Node::Var(var) => Some(&var.refname),
                            _ => return None,
                        }
                    }
                    None => None,
                };
                e.group_end();
                e.indent_start();
                for when in &stmt.case_when_list {
                    e.line(LineType::Hard);
                    e.group_start();
                    emit_keyword(e, "WHEN");
                    e.space();
                    let expr = when.expr.as_ref()?;
                    match operand {
                        Some(operand) => {
                            let values = expr
                                .query
                                .strip_prefix(&format!("\"{operand}\" IN ("))?
                                .strip_suffix(')')?;
                            Self::emit_values(e, values);
                        }
                        None => Self::emit_expr(e, expr),
                    }
                    e.space();
                    emit_keyword(e, "THEN");
                    e.group_end();
                    self.emit_stmts(e, &when.stmts)?;
                }
                if stmt.have_else {
                    e.line(LineType::Hard);
                    emit_keyword(e, "ELSE");
                    self.emit_stmts(e, &stmt.else_stmts)?;
                }
                e.indent_end();
                e.line(LineType::Hard);
                emit_keywords(e, "END CASE");
            }
            Stmt::StmtLoop(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                emit_keyword(e, "LOOP");
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtWhile(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                Self::emit_header(e, "WHILE", stmt.cond.as_ref(), "LOOP")?;
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtFori(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                self.emit_for_header(e, stmt.var_dno, |e| {
                    if stmt.reverse != 0 {
                        emit_keyword(e, "REVERSE");
                        e.space();
                    }
                    Self::emit_expr(e, stmt.lower.as_ref()?);
                    e.token(TokenKind::IDENT("..".to_string()));
                    Self::emit_expr(e, stmt.upper.as_ref()?);
                    if let Some(step) = &stmt.step {
                        e.line(LineType::SoftOrSpace);
                        emit_keyword(e, "BY");
                        e.space();
                        Self::emit_expr(e, step);
                    }
                    Some(())
                })?;
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtFors(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                self.emit_for_header(e, stmt.var_dno, |e| {
                    Self::emit_expr(e, stmt.query.as_ref()?);
                    Some(())
                })?;
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtForc(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                self.emit_for_header(e, stmt.var_dno, |e| {
                    self.emit_target(e, stmt.curvar)?;
                    Self::emit_cursor_arguments(e, stmt.argquery.as_ref())
                })?;
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtDynfors(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                self.emit_for_header(e, stmt.var_dno, |e| {
                    emit_keyword(e, "EXECUTE");
                    e.space();
                    Self::emit_expr(e, stmt.query.as_ref()?);
                    Self::emit_using(e, &stmt.params);
                    Some(())
                })?;
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            Stmt::StmtForeachA(stmt) => {
                Self::emit_loop_label(e, &stmt.label);
                e.group_start();
                emit_keyword(e, "FOREACH");
                e.space();
                self.emit_target(e, stmt.varno)?;
                if stmt.slice > 0 {
                    e.space();
                    emit_keyword(e, "SLICE");
                    e.space();
                    e.token(TokenKind::INT_NUMBER(i64::from(stmt.slice)));
                }
                e.space();
                emit_keywords(e, "IN ARRAY");
                e.indent_start();
                e.line(LineType::SoftOrSpace);
                Self::emit_expr(e, stmt.expr.as_ref()?);
                e.indent_end();
                e.line(LineType::SoftOrSpace);
                emit_keyword(e, "LOOP");
                e.group_end();
                self.emit_loop_end(e, &stmt.body, &stmt.label)?;
            }
            _ => return None,
        }
        Some(())
    }

    /// Emits a statement without statements of its own.
    fn emit_simple_stmt(&self, e: &mut EventEmitter, node: &Stmt) -> Option<()> {
        match node {
            Stmt::StmtAssign(assign) => {
                let expr = assign.expr.as_ref()?;
                // A value with clauses, `x := a FROM t`, stays as written.
                let sql = ExprSql::of(expr);
                let (target, value) = match &sql {
                    ExprSql::Assignment { target, value } => (target, ExprSql::values(value)),
                    _ => {
                        Self::emit_written(e, &expr.query);
                        return Some(());
                    }
                };
                match value.as_deref() {
                    Some([value]) => {
                        e.token(TokenKind::IDENT(target.to_string()));
                        e.space();
                        Self::emit_assign_operator(e);
                        e.space();
                        emit_node(e, value);
                    }
                    _ => Self::emit_written(e, &expr.query),
                }
            }
            Stmt::StmtExit(stmt) => {
                emit_keyword(e, if stmt.is_exit { "EXIT" } else { "CONTINUE" });
                if !stmt.label.is_empty() {
                    e.space();
                    Self::emit_name(e, &stmt.label);
                }
                if let Some(cond) = &stmt.cond {
                    e.line(LineType::SoftOrSpace);
                    emit_keyword(e, "WHEN");
                    e.space();
                    Self::emit_expr(e, cond);
                }
            }
            Stmt::StmtReturn(stmt) => {
                emit_keyword(e, "RETURN");
                self.emit_return_value(e, stmt.expr.as_ref(), stmt.retvarno)?;
            }
            Stmt::StmtReturnNext(stmt) => {
                emit_keywords(e, "RETURN NEXT");
                self.emit_return_value(e, stmt.expr.as_ref(), stmt.retvarno)?;
            }
            Stmt::StmtReturnQuery(stmt) => {
                emit_keywords(e, "RETURN QUERY");
                match (&stmt.query, &stmt.dynquery) {
                    (Some(query), None) => {
                        e.indent_start();
                        e.line(LineType::SoftOrSpace);
                        Self::emit_expr(e, query);
                        e.indent_end();
                    }
                    (None, Some(dynquery)) => {
                        e.space();
                        emit_keyword(e, "EXECUTE");
                        e.space();
                        Self::emit_expr(e, dynquery);
                        Self::emit_using(e, &stmt.params);
                    }
                    _ => return None,
                }
            }
            Stmt::StmtRaise(stmt) => {
                emit_keyword(e, "RAISE");
                let rethrows = stmt.condname.is_empty()
                    && stmt.message.is_empty()
                    && stmt.params.is_empty()
                    && stmt.options.is_empty();
                if rethrows {
                    return Some(());
                }
                let (_, level) = RAISE_LEVELS
                    .iter()
                    .find(|(level, _)| *level == stmt.elog_level)?;
                e.space();
                emit_keyword(e, level);
                if !stmt.condname.is_empty() {
                    e.space();
                    Self::emit_condition(e, &stmt.condname);
                } else if !stmt.message.is_empty() {
                    e.space();
                    emit_single_quoted_str(e, &stmt.message);
                    for param in &stmt.params {
                        e.token(TokenKind::COMMA);
                        e.line(LineType::SoftOrSpace);
                        Self::emit_expr(e, param);
                    }
                }
                if !stmt.options.is_empty() {
                    e.line(LineType::SoftOrSpace);
                    emit_keyword(e, "USING");
                    e.indent_start();
                    for (index, option) in stmt.options.iter().enumerate() {
                        if index > 0 {
                            e.token(TokenKind::COMMA);
                        }
                        e.line(LineType::SoftOrSpace);
                        emit_keyword(e, Self::raise_option(option.opt_type())?);
                        e.space();
                        e.token(TokenKind::IDENT("=".to_string()));
                        e.space();
                        Self::emit_expr(e, option.expr.as_ref()?);
                    }
                    e.indent_end();
                }
            }
            Stmt::StmtAssert(stmt) => {
                emit_keyword(e, "ASSERT");
                e.space();
                Self::emit_expr(e, stmt.cond.as_ref()?);
                if let Some(message) = &stmt.message {
                    e.token(TokenKind::COMMA);
                    e.line(LineType::SoftOrSpace);
                    Self::emit_expr(e, message);
                }
            }
            Stmt::StmtExecsql(stmt) => {
                let sql = stmt.sqlstmt.as_ref()?;
                let mut into = None;
                if stmt.into {
                    let start = e.events.len();
                    self.emit_into(e, stmt.strict, stmt.target_dno)?;
                    into = Some(e.events.split_off(start));
                }
                match ExprSql::of(sql) {
                    // A SELECT writes `INTO` after its select list.
                    ExprSql::Statement(statement)
                        if matches!(*statement, NodeEnum::SelectStmt(_)) =>
                    {
                        e.set_select_into(into);
                        emit_node_enum(e, &statement);
                        into = e.take_select_into();
                    }
                    ExprSql::Statement(statement) => emit_node_enum(e, &statement),
                    _ => Self::emit_written(e, &sql.query),
                }
                // PL/pgSQL takes `INTO` from anywhere in the statement.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3028
                if let Some(into) = into {
                    e.line(LineType::SoftOrSpace);
                    e.events.extend(into);
                }
            }
            Stmt::StmtDynexecute(stmt) => {
                emit_keyword(e, "EXECUTE");
                e.space();
                Self::emit_expr(e, stmt.query.as_ref()?);
                if stmt.into {
                    e.line(LineType::SoftOrSpace);
                    self.emit_into(e, stmt.strict, stmt.target_dno)?;
                }
                Self::emit_using(e, &stmt.params);
            }
            Stmt::StmtGetdiag(stmt) => {
                emit_keyword(e, "GET");
                if stmt.is_stacked {
                    e.space();
                    emit_keyword(e, "STACKED");
                }
                e.space();
                emit_keyword(e, "DIAGNOSTICS");
                e.indent_start();
                for (index, item) in stmt.diag_items.iter().enumerate() {
                    if index > 0 {
                        e.token(TokenKind::COMMA);
                    }
                    e.line(LineType::SoftOrSpace);
                    self.emit_target(e, item.target)?;
                    e.space();
                    e.token(TokenKind::IDENT("=".to_string()));
                    e.space();
                    emit_keyword(e, Self::diagnostics_item(item.kind())?);
                }
                e.indent_end();
            }
            Stmt::StmtOpen(stmt) => {
                emit_keyword(e, "OPEN");
                e.space();
                self.emit_target(e, stmt.curvar)?;
                if stmt.argquery.is_some() {
                    Self::emit_cursor_arguments(e, stmt.argquery.as_ref())?;
                } else if stmt.query.is_some() || stmt.dynquery.is_some() {
                    if stmt.cursor_options & CURSOR_OPT_NO_SCROLL != 0 {
                        e.space();
                        emit_keywords(e, "NO SCROLL");
                    } else if stmt.cursor_options & CURSOR_OPT_SCROLL != 0 {
                        e.space();
                        emit_keyword(e, "SCROLL");
                    }
                    e.space();
                    emit_keyword(e, "FOR");
                    match (&stmt.query, &stmt.dynquery) {
                        (Some(query), None) => {
                            e.indent_start();
                            e.line(LineType::SoftOrSpace);
                            Self::emit_expr(e, query);
                            e.indent_end();
                        }
                        (None, Some(dynquery)) => {
                            e.space();
                            emit_keyword(e, "EXECUTE");
                            e.space();
                            Self::emit_expr(e, dynquery);
                            Self::emit_using(e, &stmt.params);
                        }
                        _ => return None,
                    }
                }
            }
            Stmt::StmtFetch(stmt) => {
                emit_keyword(e, if stmt.is_move { "MOVE" } else { "FETCH" });
                if Self::emit_fetch_direction(e, stmt)? {
                    e.space();
                    emit_keyword(e, "FROM");
                }
                e.space();
                self.emit_target(e, stmt.curvar)?;
                if !stmt.is_move {
                    e.line(LineType::SoftOrSpace);
                    self.emit_into(e, false, stmt.target_dno)?;
                }
            }
            Stmt::StmtClose(stmt) => {
                emit_keyword(e, "CLOSE");
                e.space();
                self.emit_target(e, stmt.curvar)?;
            }
            Stmt::StmtPerform(stmt) => {
                let expr = stmt.expr.as_ref()?;
                // PL/pgSQL keeps `PERFORM ...` as `SELECT ...`.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L896
                let start = e.events.len();
                Self::emit_expr(e, expr);
                let first = e
                    .events
                    .iter()
                    .skip(start)
                    .position(|event| !matches!(event, LayoutEvent::GroupStart));
                match first.and_then(|offset| e.events.get_mut(start + offset)) {
                    Some(event @ LayoutEvent::Token(TokenKind::SELECT_KW)) => {
                        *event = LayoutEvent::Token(TokenKind::WORD("PERFORM".to_string()));
                    }
                    _ => {
                        e.events.truncate(start);
                        emit_keyword(e, "PERFORM");
                        Self::emit_written(e, expr.query.strip_prefix("SELECT")?);
                    }
                }
            }
            Stmt::StmtCall(stmt) => Self::emit_expr(e, stmt.expr.as_ref()?),
            Stmt::StmtCommit(stmt) => {
                emit_keyword(e, "COMMIT");
                if stmt.chain {
                    e.space();
                    emit_keywords(e, "AND CHAIN");
                }
            }
            Stmt::StmtRollback(stmt) => {
                emit_keyword(e, "ROLLBACK");
                if stmt.chain {
                    e.space();
                    emit_keywords(e, "AND CHAIN");
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// Emits `keyword <expr> closing`, like `IF x > 0 THEN`.
    fn emit_header(
        e: &mut EventEmitter,
        keyword: &str,
        expr: Option<&PLpgSqlExpr>,
        closing: &str,
    ) -> Option<()> {
        e.group_start();
        emit_keyword(e, keyword);
        e.space();
        e.indent_start();
        Self::emit_expr(e, expr?);
        e.indent_end();
        e.space();
        emit_keyword(e, closing);
        e.group_end();
        Some(())
    }

    /// Emits `FOR target IN <source> LOOP`.
    fn emit_for_header(
        &self,
        e: &mut EventEmitter,
        target: i32,
        source: impl FnOnce(&mut EventEmitter) -> Option<()>,
    ) -> Option<()> {
        e.group_start();
        emit_keyword(e, "FOR");
        e.space();
        self.emit_target(e, target)?;
        e.space();
        emit_keyword(e, "IN");
        e.indent_start();
        e.line(LineType::SoftOrSpace);
        source(e)?;
        e.indent_end();
        e.line(LineType::SoftOrSpace);
        emit_keyword(e, "LOOP");
        e.group_end();
        Some(())
    }

    fn emit_loop_label(e: &mut EventEmitter, label: &str) {
        if !label.is_empty() {
            Self::emit_label(e, label);
            e.line(LineType::Hard);
        }
    }

    /// Emits the statements of a loop and its `END LOOP`.
    fn emit_loop_end(&self, e: &mut EventEmitter, body: &[PLpgSqlStmt], label: &str) -> Option<()> {
        self.emit_stmts(e, body)?;
        e.line(LineType::Hard);
        emit_keywords(e, "END LOOP");
        if !label.is_empty() {
            e.space();
            Self::emit_name(e, label);
        }
        Some(())
    }

    fn emit_label(e: &mut EventEmitter, label: &str) {
        e.token(TokenKind::IDENT("<<".to_string()));
        Self::emit_name(e, label);
        e.token(TokenKind::IDENT(">>".to_string()));
    }

    fn emit_assign_operator(e: &mut EventEmitter) {
        e.token(TokenKind::IDENT(":=".to_string()));
    }

    /// Emits `INTO [STRICT] target`.
    fn emit_into(&self, e: &mut EventEmitter, strict: bool, target: i32) -> Option<()> {
        emit_keyword(e, "INTO");
        if strict {
            e.space();
            emit_keyword(e, "STRICT");
        }
        e.space();
        self.emit_target(e, target)
    }

    /// Emits `USING a, b` of dynamic SQL, if there are parameters.
    fn emit_using(e: &mut EventEmitter, params: &[PLpgSqlExpr]) {
        if params.is_empty() {
            return;
        }
        e.line(LineType::SoftOrSpace);
        emit_keyword(e, "USING");
        e.space();
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                e.token(TokenKind::COMMA);
                e.line(LineType::SoftOrSpace);
            }
            Self::emit_expr(e, param);
        }
    }

    /// Emits the value of `RETURN` and `RETURN NEXT`: an expression, a variable, which PL/pgSQL
    /// keeps as its number, or nothing, also in a function with output parameters, where it
    /// returns them.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3355
    fn emit_return_value(
        &self,
        e: &mut EventEmitter,
        expr: Option<&PLpgSqlExpr>,
        retvarno: i32,
    ) -> Option<()> {
        if let Some(expr) = expr {
            e.space();
            Self::emit_expr(e, expr);
        } else if retvarno >= 0 && retvarno != self.function.out_param_varno {
            e.space();
            self.emit_target(e, retvarno)?;
        }
        Some(())
    }

    /// Emits the direction of `FETCH` and `MOVE`, and whether it wrote one, which `FROM` then
    /// follows.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3197
    fn emit_fetch_direction(e: &mut EventEmitter, stmt: &PLpgSqlStmtFetch) -> Option<bool> {
        let direction = stmt.direction();
        if let Some(count) = &stmt.expr {
            let keyword = match direction {
                FetchDirection::FetchForward => "FORWARD",
                FetchDirection::FetchBackward => "BACKWARD",
                FetchDirection::FetchAbsolute => "ABSOLUTE",
                FetchDirection::FetchRelative => "RELATIVE",
                FetchDirection::Undefined => return None,
            };
            e.space();
            emit_keyword(e, keyword);
            e.space();
            Self::emit_expr(e, count);
            return Some(true);
        }
        let words = match (direction, stmt.how_many) {
            (FetchDirection::FetchForward, 1) => return Some(false),
            (FetchDirection::FetchBackward, 1) => "PRIOR",
            (FetchDirection::FetchAbsolute, 1) => "FIRST",
            (FetchDirection::FetchAbsolute, -1) => "LAST",
            (FetchDirection::FetchForward, FETCH_ALL) => "ALL",
            (FetchDirection::FetchBackward, FETCH_ALL) => "BACKWARD ALL",
            _ => return None,
        };
        e.space();
        emit_keywords(e, words);
        Some(true)
    }

    /// Emits the arguments of a bound cursor, `(a, b)` or `(k := a)`, which PL/pgSQL keeps as
    /// the select list `a, b` or `a AS k`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
    fn emit_cursor_arguments(e: &mut EventEmitter, argquery: Option<&PLpgSqlExpr>) -> Option<()> {
        let Some(argquery) = argquery else {
            return Some(());
        };
        let ExprSql::Select(select) = ExprSql::of(argquery) else {
            return None;
        };
        e.token(TokenKind::L_PAREN);
        for (index, target) in select.target_list.iter().enumerate() {
            let NodeEnum::ResTarget(target) = target.node.as_ref()? else {
                return None;
            };
            if index > 0 {
                e.token(TokenKind::COMMA);
                e.line(LineType::SoftOrSpace);
            }
            if !target.name.is_empty() {
                Self::emit_name(e, &target.name);
                e.space();
                Self::emit_assign_operator(e);
                e.space();
            }
            emit_node(e, target.val.as_deref()?);
        }
        e.token(TokenKind::R_PAREN);
        Some(())
    }

    /// Emits the values of a `WHEN` of a `CASE` statement with an operand, `1, 2`.
    fn emit_values(e: &mut EventEmitter, values: &str) {
        let expr = PLpgSqlExpr {
            query: values.to_string(),
            parse_mode: RAW_PARSE_PLPGSQL_EXPR,
            ..Default::default()
        };
        let ExprSql::Select(select) = ExprSql::of(&expr) else {
            return Self::emit_written(e, values);
        };
        let Some(values) = ExprSql::values(&select) else {
            return Self::emit_written(e, &expr.query);
        };
        for (index, value) in values.into_iter().enumerate() {
            if index > 0 {
                e.token(TokenKind::COMMA);
                e.line(LineType::SoftOrSpace);
            }
            emit_node(e, value);
        }
    }

    /// Emits an expression through the emitters of its SQL, or as written, see [`ExprSql`].
    fn emit_expr(e: &mut EventEmitter, expr: &PLpgSqlExpr) {
        match ExprSql::of(expr) {
            ExprSql::Statement(statement) => emit_node_enum(e, &statement),
            ExprSql::Select(select) => match ExprSql::values(&select).as_deref() {
                Some([value]) => emit_node(e, value),
                _ => Self::emit_written(e, &expr.query),
            },
            ExprSql::Assignment { .. } | ExprSql::Written(_) => {
                Self::emit_written(e, &expr.query);
            }
        }
    }

    /// Emits text as written. A `--` comment at its end runs to the end of the line, so a line
    /// break follows it.
    fn emit_written(e: &mut EventEmitter, text: &str) {
        e.token(TokenKind::IDENT(text.to_string()));
        let ends_in_line_comment = pgls_query::scan(text).ok().is_some_and(|scan| {
            scan.tokens
                .last()
                .is_some_and(|token| token.token() == Token::SqlComment)
        });
        if ends_in_line_comment {
            e.line(LineType::Hard);
        }
    }

    /// Emits a variable as the target of a loop or `INTO`, or as a cursor: its name, the names of
    /// a list of variables, which PL/pgSQL keeps as they were written, or the field of a record.
    fn emit_target(&self, e: &mut EventEmitter, dno: i32) -> Option<()> {
        match self.datum(dno)? {
            p_lpg_sql_datum::Node::Var(var) => Self::emit_name(e, &var.refname),
            p_lpg_sql_datum::Node::Rec(rec) => Self::emit_name(e, &rec.refname),
            p_lpg_sql_datum::Node::Row(row) => {
                // A list of variables, `(unnamed row)`.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
                if row.fields.is_empty() || row.refname != "(unnamed row)" {
                    return None;
                }
                for (index, field) in row.fields.iter().enumerate() {
                    if index > 0 {
                        e.token(TokenKind::COMMA);
                        e.space();
                    }
                    for (part, name) in field.name.split('.').enumerate() {
                        if part > 0 {
                            e.token(TokenKind::DOT);
                        }
                        Self::emit_name(e, name);
                    }
                }
            }
            p_lpg_sql_datum::Node::Recfield(field) => {
                match self.datum(field.recparentno)? {
                    p_lpg_sql_datum::Node::Rec(rec) => Self::emit_name(e, &rec.refname),
                    _ => return None,
                }
                e.token(TokenKind::DOT);
                Self::emit_name(e, &field.fieldname);
            }
        }
        Some(())
    }

    /// Emits a name that PL/pgSQL reads, like a variable or a label, quoted if it needs quotes.
    fn emit_name(e: &mut EventEmitter, name: &str) {
        if NamePosition::Plpgsql.needs_quotes(name) {
            emit_identifier(e, name);
        } else {
            e.token(TokenKind::IDENT(name.to_string()));
        }
    }

    fn datum(&self, dno: i32) -> Option<&'a p_lpg_sql_datum::Node> {
        self.function
            .datums
            .get(usize::try_from(dno).ok()?)?
            .node
            .as_ref()
    }

    fn raise_option(option: PLpgSqlRaiseOptionType) -> Option<&'static str> {
        Some(match option {
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionErrcode => "ERRCODE",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionMessage => "MESSAGE",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionDetail => "DETAIL",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionHint => "HINT",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionColumn => "COLUMN",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionConstraint => "CONSTRAINT",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionDatatype => "DATATYPE",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionTable => "TABLE",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionSchema => "SCHEMA",
            PLpgSqlRaiseOptionType::PlpgsqlRaiseOptionTypeUndefined => return None,
        })
    }

    /// The word of an item of `GET DIAGNOSTICS`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1112
    fn diagnostics_item(kind: PLpgSqlGetdiagKind) -> Option<&'static str> {
        Some(match kind {
            PLpgSqlGetdiagKind::PlpgsqlGetdiagRowCount => "ROW_COUNT",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagRoutineOid => "PG_ROUTINE_OID",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagContext => "PG_CONTEXT",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorContext => "PG_EXCEPTION_CONTEXT",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorDetail => "PG_EXCEPTION_DETAIL",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorHint => "PG_EXCEPTION_HINT",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagReturnedSqlstate => "RETURNED_SQLSTATE",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagColumnName => "COLUMN_NAME",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagConstraintName => "CONSTRAINT_NAME",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagDatatypeName => "PG_DATATYPE_NAME",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagMessageText => "MESSAGE_TEXT",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagTableName => "TABLE_NAME",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagSchemaName => "SCHEMA_NAME",
            PLpgSqlGetdiagKind::PlpgsqlGetdiagKindUndefined => return None,
        })
    }
}
