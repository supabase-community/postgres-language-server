use crate::NodeEnum;
use crate::protobuf::{PLpgSqlExpr, ScanToken, SelectStmt, Token};

/// The `parse_mode` of an expression that is a whole SQL statement, [`RAW_PARSE_DEFAULT`]. The
/// others are expressions and assignments, like `x > 0` and `x := f(y)`.
///
/// [`RAW_PARSE_DEFAULT`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/parser.h#L41
const RAW_PARSE_DEFAULT: i32 = 0;

/// The `parse_mode` of an expression, `RAW_PARSE_PLPGSQL_EXPR`, which Postgres parses like a
/// `SELECT` without its keyword ([`PLpgSQL_Expr`]).
///
/// [`PLpgSQL_Expr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17560
const RAW_PARSE_PLPGSQL_EXPR: i32 = 2;

/// The `parse_mode`s of an assignment `target := value`, `RAW_PARSE_PLPGSQL_ASSIGN1` to `3` by
/// the number of names of its target ([`PLAssignStmt`]).
///
/// [`PLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17597
const RAW_PARSE_PLPGSQL_ASSIGN: std::ops::RangeInclusive<i32> = 3..=5;

impl PLpgSqlExpr {
    /// Whether the expression is a whole SQL statement, like the `SELECT ...` of
    /// `FOR r IN SELECT ...`, and not an expression like `x > 0`.
    pub fn is_statement(&self) -> bool {
        self.parse_mode == RAW_PARSE_DEFAULT
    }

    /// The value of an expression that isn't a statement, a suffix of its query: the query of
    /// an expression like `x > 0`, and the value of an assignment, see [`Self::assignment`].
    /// Postgres parses both like a `SELECT` without its keyword. `None` for a statement, and for
    /// an assignment that doesn't scan.
    ///
    /// Cost: a scan of the query of an assignment.
    pub fn value(&self) -> Option<&str> {
        if self.parse_mode == RAW_PARSE_PLPGSQL_EXPR {
            return Some(&self.query);
        }
        self.assignment().map(|(_, value)| value)
    }

    /// The target and the value of an assignment `target := value`: the target as written,
    /// without the whitespace around it, which can be qualified and have subscripts, and what
    /// comes after its first `:=` or `=` outside of subscripts, a suffix of the query. Postgres
    /// parses the value like a `SELECT` without its keyword ([`PLAssignStmt`]). `None` if the
    /// expression isn't an assignment, or doesn't scan.
    ///
    /// Cost: a scan of the query.
    ///
    /// [`PLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17597
    pub fn assignment(&self) -> Option<(&str, &str)> {
        if !RAW_PARSE_PLPGSQL_ASSIGN.contains(&self.parse_mode) {
            return None;
        }
        let query = self.query.as_str();
        let scanned = crate::scan(query).ok()?;
        let mut depth = 0usize;
        let equals = scanned.tokens.iter().find(|token| {
            match token.token() {
                Token::Ascii91 => depth += 1,
                Token::Ascii93 => depth = depth.saturating_sub(1),
                Token::ColonEquals | Token::Ascii61 => return depth == 0,
                _ => {}
            }
            false
        })?;
        let target = query.get(..usize::try_from(equals.start).ok()?)?.trim();
        let value = query.get(usize::try_from(equals.end).ok()?..)?;
        Some((target, value))
    }

    /// The SQL of the expression, parsed the way PL/pgSQL has Postgres parse it, or its text as
    /// written if it has a comment, which the tree of the SQL doesn't keep, or doesn't parse.
    ///
    /// Cost: a scan of the query and a parse of its SQL.
    pub fn sql(&self) -> PLpgSqlExprSql<'_> {
        let query = self.query.as_str();
        let written = PLpgSqlExprSql::Written(query);
        let Ok(scan) = crate::scan(query) else {
            return written;
        };
        if scan.tokens.iter().any(ScanToken::is_comment) {
            return written;
        }
        let sql = if self.is_statement() {
            crate::parse(query)
                .ok()
                .and_then(|parsed| parsed.into_root())
                .map(|statement| PLpgSqlExprSql::Statement(Box::new(statement)))
        } else if RAW_PARSE_PLPGSQL_ASSIGN.contains(&self.parse_mode) {
            self.assignment().and_then(|(target, value)| {
                Some(PLpgSqlExprSql::Assignment {
                    target,
                    value: PLpgSqlExprSql::select(value)?,
                })
            })
        } else {
            PLpgSqlExprSql::select(query).map(PLpgSqlExprSql::Select)
        };
        sql.unwrap_or(written)
    }
}

/// The SQL of a [`PLpgSqlExpr`], see [`PLpgSqlExpr::sql`].
#[derive(Debug)]
pub enum PLpgSqlExprSql<'a> {
    /// A statement, like the query of `RETURN QUERY` or a statement of its own.
    Statement(Box<NodeEnum>),
    /// An expression, which Postgres parses like the select list and the clauses of a `SELECT`
    /// (`PLpgSQL_Expr`), so as `SELECT <expression>`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17560
    Select(Box<SelectStmt>),
    /// An assignment, `target := value`, with the target as written, see
    /// [`PLpgSqlExpr::assignment`].
    Assignment {
        target: &'a str,
        value: Box<SelectStmt>,
    },
    /// Text that doesn't parse, or has a comment.
    Written(&'a str),
}

impl PLpgSqlExprSql<'_> {
    /// `SELECT <expression>`.
    fn select(expression: &str) -> Option<Box<SelectStmt>> {
        match crate::parse(&format!("SELECT {expression}"))
            .ok()?
            .into_root()?
        {
            NodeEnum::SelectStmt(select) => Some(select),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PLpgSqlExprSql;
    use crate::parse_plpgsql;

    #[test]
    fn values_of_expressions_and_assignments() {
        let result = parse_plpgsql(
            "create function f(a int) returns int language plpgsql as $$
            declare
              x int := a + 1;
            begin
              x := x * 2;
              perform x;
              if x > 0 then return x; end if;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let values: Vec<_> = function
            .expressions()
            .map(|expr| (expr.query.as_str(), expr.value()))
            .collect();
        assert_eq!(
            values,
            [
                ("a + 1", Some("a + 1")),
                ("x := x * 2", Some(" x * 2")),
                ("SELECT x", None),
                // `RETURN x` returns the variable, without an expression.
                ("x > 0", Some("x > 0")),
            ]
        );
    }

    #[test]
    fn assignments_have_a_target_and_a_value() {
        let result = parse_plpgsql(
            "create function f(a int) returns int language plpgsql as $$
            declare
              x int := a + 1;
              arr int[];
              r record;
            begin
              x := x * 2;
              arr[x = 1] = 3;
              r.f := 'a:=b';
              if x > 0 then return x + 1; end if;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let assignments: Vec<_> = function
            .expressions()
            .map(|expr| (expr.query.as_str(), expr.assignment()))
            .collect();
        assert_eq!(
            assignments,
            [
                // A default is an expression, not an assignment.
                ("a + 1", None),
                ("x := x * 2", Some(("x", " x * 2"))),
                // The `=` of a subscript isn't that of the assignment.
                ("arr[x = 1] = 3", Some(("arr[x = 1]", " 3"))),
                ("r.f := 'a:=b'", Some(("r.f", " 'a:=b'"))),
                ("x > 0", None),
                ("x + 1", None),
            ]
        );
    }

    #[test]
    fn parses_the_sql_of_expressions() {
        let result = parse_plpgsql(
            "create function f(a int) returns void language plpgsql as $$
            declare
              c cursor (k int) for select k;
              x int;
            begin
              x := a + 1;
              x := count(*) from t;
              if a /* odd */ > 0 then perform g(); end if;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let sql: Vec<_> = function
            .expressions()
            .map(|expr| match expr.sql() {
                PLpgSqlExprSql::Statement(_) => "statement".to_string(),
                PLpgSqlExprSql::Select(select) => {
                    format!(
                        "select of {:?}",
                        select.select_list_values().map(|v| v.len())
                    )
                }
                PLpgSqlExprSql::Assignment { target, value } => {
                    format!(
                        "{target} := {:?}",
                        value.select_list_values().map(|v| v.len())
                    )
                }
                PLpgSqlExprSql::Written(text) => format!("written {text}"),
            })
            .collect();
        assert_eq!(
            sql,
            [
                "statement",
                "x := Some(1)",
                // A value with clauses has no plain select list.
                "x := None",
                "written a /* odd */ > 0",
                "statement",
            ]
        );
        assert_eq!(function.cursor_arguments().len(), 1);
    }
}
