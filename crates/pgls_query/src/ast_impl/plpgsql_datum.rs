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

    /// The name of a variable, row or record, as PL/pgSQL keeps it: folded to lower case unless
    /// it was quoted, `$1` for an unnamed parameter. `None` for a field of a record.
    pub fn name(&self) -> Option<&str> {
        match self.node.as_ref()? {
            p_lpg_sql_datum::Node::Var(var) => Some(&var.refname),
            p_lpg_sql_datum::Node::Row(row) => Some(&row.refname),
            p_lpg_sql_datum::Node::Rec(rec) => Some(&rec.refname),
            p_lpg_sql_datum::Node::Recfield(_) => None,
        }
    }

    /// The variables that assigning or reading the datum assigns or reads with it, as indices into
    /// [`PLpgSqlFunction::datums`](crate::protobuf::PLpgSqlFunction::datums): the fields of a row,
    /// like the row of `INTO a, b` or of the `OUT` parameters, and the record of a field of a
    /// record, like `r` of `r.f := 1`.
    pub fn members(&self) -> Vec<usize> {
        let dnos = match &self.node {
            Some(p_lpg_sql_datum::Node::Row(row)) => {
                row.fields.iter().map(|field| field.varno).collect()
            }
            Some(p_lpg_sql_datum::Node::Recfield(field)) => vec![field.recparentno],
            _ => Vec::new(),
        };
        // A dropped column of a row has no variable, -1.
        dnos.into_iter()
            .filter_map(|dno| usize::try_from(dno).ok())
            .collect()
    }

    /// The default value of a variable, which PL/pgSQL assigns to it at the start of its block.
    pub fn default_value(&self) -> Option<&PLpgSqlExpr> {
        match self.node.as_ref()? {
            p_lpg_sql_datum::Node::Var(var) => var.default_val.as_ref(),
            p_lpg_sql_datum::Node::Row(row) => row.default_val.as_ref(),
            p_lpg_sql_datum::Node::Rec(rec) => rec.default_val.as_ref(),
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
