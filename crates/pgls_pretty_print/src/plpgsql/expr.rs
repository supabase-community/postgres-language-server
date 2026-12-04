//! The SQL of a PL/pgSQL expression, parsed the way PL/pgSQL has Postgres parse it.

use pgls_query::{
    NodeEnum,
    protobuf::{Node, PLpgSqlExpr, ScanToken, SelectStmt, SetOperation, Token},
};

use crate::normalize::normalize_ast;

/// The SQL of an expression of a PL/pgSQL function, see [`PLpgSqlExpr`].
#[derive(Debug)]
pub(crate) enum ExprSql<'a> {
    /// A statement, like the query of `RETURN QUERY` or a statement of its own.
    Statement(Box<NodeEnum>),
    /// An expression, which Postgres parses like the select list and the clauses of a `SELECT`
    /// (`PLpgSQL_Expr`), so as `SELECT <expression>`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17560
    Select(Box<SelectStmt>),
    /// An assignment, `target := value`, with the target as written (`PLAssignStmt`).
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17597
    Assignment {
        target: &'a str,
        value: Box<SelectStmt>,
    },
    /// Text that doesn't parse, or has a comment, which the printer keeps as written.
    Written(&'a str),
}

impl<'a> ExprSql<'a> {
    /// The SQL of `expr`, or its text as written if it has a comment, which the tree of the SQL
    /// doesn't keep, or doesn't parse.
    pub(crate) fn of(expr: &'a PLpgSqlExpr) -> Self {
        let query = expr.query.as_str();
        let Ok(scan) = pgls_query::scan(query) else {
            return Self::Written(query);
        };
        if scan.tokens.iter().any(ScanToken::is_comment) {
            return Self::Written(query);
        }
        Self::parse(expr, &scan.tokens).unwrap_or(Self::Written(query))
    }

    fn parse(expr: &'a PLpgSqlExpr, tokens: &[ScanToken]) -> Option<Self> {
        let query = expr.query.as_str();
        if expr.is_statement() {
            return pgls_query::parse(query)
                .ok()?
                .into_root()
                .map(|statement| Self::Statement(Box::new(statement)));
        }
        if !expr.is_assignment() {
            return Some(Self::Select(Self::select(query)?));
        }
        // The target ends at the first `:=` or `=` outside its subscripts.
        let mut depth = 0usize;
        let equals = tokens.iter().find(|token| {
            match token.token() {
                Token::Ascii91 => depth += 1,
                Token::Ascii93 => depth = depth.saturating_sub(1),
                Token::ColonEquals | Token::Ascii61 if depth == 0 => return true,
                _ => {}
            }
            false
        })?;
        let target = query.get(..usize::try_from(equals.start).ok()?)?.trim_end();
        let value = query.get(usize::try_from(equals.end).ok()?..)?;
        Some(Self::Assignment {
            target,
            value: Self::select(value)?,
        })
    }

    /// `SELECT <expression>`.
    fn select(expression: &str) -> Option<Box<SelectStmt>> {
        match pgls_query::parse(&format!("SELECT {expression}"))
            .ok()?
            .into_root()?
        {
            NodeEnum::SelectStmt(select) => Some(select),
            _ => None,
        }
    }

    /// The expressions of a `SELECT` that only has a select list without names, the values of
    /// an expression like `x > 0` or the list of a `WHEN` of a `CASE` statement.
    pub(crate) fn values(select: &SelectStmt) -> Option<Vec<&Node>> {
        let only_a_select_list = select.op() == SetOperation::SetopNone
            && select.distinct_clause.is_empty()
            && select.into_clause.is_none()
            && select.from_clause.is_empty()
            && select.where_clause.is_none()
            && select.group_clause.is_empty()
            && select.having_clause.is_none()
            && select.window_clause.is_empty()
            && select.values_lists.is_empty()
            && select.sort_clause.is_empty()
            && select.limit_offset.is_none()
            && select.limit_count.is_none()
            && select.locking_clause.is_empty()
            && select.with_clause.is_none();
        if !only_a_select_list {
            return None;
        }
        select
            .target_list
            .iter()
            .map(|target| match target.node.as_ref()? {
                NodeEnum::ResTarget(target) if target.name.is_empty() => target.val.as_deref(),
                _ => None,
            })
            .collect()
    }

    /// What the round trip compares: the tree of the SQL, normalized like the formatter's
    /// round trip of a statement normalizes it, or the text as written.
    pub(crate) fn normalized(self) -> NormalizedExpr {
        match self {
            Self::Statement(mut statement) => {
                normalize_ast(&mut statement);
                NormalizedExpr::Statement(*statement)
            }
            Self::Select(select) => NormalizedExpr::Select(Self::normalized_select(select)),
            Self::Assignment { target, value } => NormalizedExpr::Assignment {
                target: target.to_string(),
                value: Self::normalized_select(value),
            },
            Self::Written(text) => NormalizedExpr::Written(text.to_string()),
        }
    }

    fn normalized_select(select: Box<SelectStmt>) -> NodeEnum {
        let mut select = NodeEnum::SelectStmt(select);
        normalize_ast(&mut select);
        select
    }
}

/// An expression as [`ExprSql::normalized`] compares it.
#[derive(Debug, PartialEq)]
pub(crate) enum NormalizedExpr {
    Statement(NodeEnum),
    Select(NodeEnum),
    Assignment { target: String, value: NodeEnum },
    Written(String),
}
