use crate::protobuf::{PLpgSqlDatum, PLpgSqlExpr, p_lpg_sql_datum};

impl PLpgSqlDatum {
    /// The line of the variable's declaration, counted from the line of the opening `$$`. `0`
    /// for the variables PL/pgSQL declares itself, like the parameters and `found`. `None` for a
    /// field of a record, which has no line.
    pub fn lineno(&self) -> Option<i32> {
        match self.node.as_ref()? {
            p_lpg_sql_datum::Node::Var(var) => Some(var.lineno),
            p_lpg_sql_datum::Node::Row(row) => Some(row.lineno),
            p_lpg_sql_datum::Node::Rec(rec) => Some(rec.lineno),
            p_lpg_sql_datum::Node::Recfield(_) => None,
        }
    }

    /// Whether the variable is declared `CONSTANT`. A row and a field of a record can't be.
    pub fn is_constant(&self) -> bool {
        match &self.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => var.isconst,
            Some(p_lpg_sql_datum::Node::Rec(rec)) => rec.isconst,
            _ => false,
        }
    }

    /// The default value of a variable, and the query of a cursor variable.
    pub fn expressions(&self) -> Vec<&PLpgSqlExpr> {
        match &self.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => [&var.default_val, &var.cursor_explicit_expr]
                .into_iter()
                .flatten()
                .collect(),
            Some(p_lpg_sql_datum::Node::Row(row)) => row.default_val.iter().collect(),
            Some(p_lpg_sql_datum::Node::Rec(rec)) => rec.default_val.iter().collect(),
            Some(p_lpg_sql_datum::Node::Recfield(_)) | None => Vec::new(),
        }
    }
}
