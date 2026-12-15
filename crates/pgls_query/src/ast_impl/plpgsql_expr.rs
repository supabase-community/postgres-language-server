use crate::protobuf::{PLpgSqlExpr, ScanToken, SelectStmt, Token, a_const};
use crate::{FoldedConstant, NodeEnum, Whitespace};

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

    /// The statement that Postgres parses the expression as: a statement as it is, and the
    /// value of an expression or assignment as a `SELECT`, see [`Self::value`]. `None` if it
    /// doesn't parse.
    ///
    /// Cost: a parse of the query.
    pub fn statement(&self) -> Option<NodeEnum> {
        let parsed = if self.is_statement() {
            crate::parse(&self.query)
        } else {
            crate::parse(&format!("SELECT {}", self.value()?))
        };
        parsed.ok()?.into_root()
    }

    /// The `SELECT` that Postgres parses the expression as: for an expression, the select list
    /// of its value and any clause of a `SELECT` after it, like `FROM` ([`PLpgSQL_Expr`]), see
    /// [`Self::value`], and for a statement, its query if that is a `SELECT`. `None` for other
    /// statements, and if it doesn't parse.
    ///
    /// Cost: a parse of the query.
    ///
    /// [`PLpgSQL_Expr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17560
    pub fn select(&self) -> Option<SelectStmt> {
        if self.is_statement() {
            SelectStmt::parse(&self.query)
        } else {
            SelectStmt::parse(&format!("SELECT {}", self.value()?))
        }
    }

    /// The value of an expression that is a single string constant, like the SQL `select 1` of
    /// `EXECUTE 'select 1'`, also an `E'...'`, `U&'...'` or dollar-quoted one, and one continued
    /// on the next line. `None` for any other expression, like a concatenation, a cast or a call
    /// of `format()`, whose value isn't certain before it runs.
    ///
    /// Cost: a scan and, for a string constant, a parse of the expression.
    pub fn string_constant(&self) -> Option<String> {
        let value = self.value()?;
        let tokens: Vec<Token> = crate::scan(value)
            .ok()?
            .tokens
            .iter()
            .map(|token| token.token())
            .filter(|token| !matches!(token, Token::SqlComment | Token::CComment))
            .collect();
        if !matches!(
            tokens.as_slice(),
            [Token::Sconst] | [Token::Usconst] | [Token::Usconst, Token::Uescape, Token::Sconst]
        ) {
            return None;
        }
        match self.constant()? {
            FoldedConstant::Other(a_const::Val::Sval(string)) => Some(string.sval),
            _ => None,
        }
    }

    /// The name of an expression that is a single unqualified name, like `sql` of `EXECUTE sql`,
    /// as Postgres reads it: folded to lower case unless it is quoted. PL/pgSQL resolves it to
    /// the innermost variable of that name ([`resolve_column_ref`]). `None` for any other
    /// expression.
    ///
    /// Cost: a parse of the expression.
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
    pub fn variable_name(&self) -> Option<String> {
        let select = self.select()?;
        let Some(NodeEnum::ColumnRef(column)) =
            select.single_expression()?.val.as_deref()?.node.as_ref()
        else {
            return None;
        };
        match column.fields.as_slice() {
            [field] => match field.node.as_ref()? {
                NodeEnum::String(name) => Some(name.sval.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The numbers of the `$n` parameters that the SQL of the expression reads, sorted and without
    /// repeats, if it is a string constant ([`Self::string_constant`]) that parses, like the
    /// value that a statement runs as dynamic SQL. `None` for other expressions, and if the `$n`
    /// of a statement of the SQL aren't the values of the `USING` clause, see
    /// [`NodeEnum::passed_parameters`].
    ///
    /// Cost: a scan and two parses of the expression, and a walk over the parsed SQL.
    pub fn dynamic_sql_parameters(&self) -> Option<Vec<i32>> {
        let sql = self.string_constant()?;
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

    /// Whether the expression is a string constant without a statement, like `''`, `';'` or a
    /// comment, see [`Self::string_constant`]: dynamic SQL that runs nothing, which Postgres
    /// parses into no statement ([`stmtmulti`] drops empty ones).
    ///
    /// Cost: [`Self::string_constant`], and a parse of its value.
    ///
    /// [`stmtmulti`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L961
    pub fn is_empty_query(&self) -> bool {
        self.string_constant().is_some_and(|sql| {
            crate::parse(&sql).is_ok_and(|parsed| parsed.protobuf.stmts.is_empty())
        })
    }

    /// The value of an expression that is a single constant, like the `true` of `WHILE true`
    /// or the `-1` of `FOR i IN -1..1`, also one that Postgres certainly folds to a constant
    /// without a catalog, like `NOT false` and `1::int`, see [`NodeEnum::folded_constant`].
    /// `None` for any other expression, like `1 + 1`, whose operator can be redefined.
    ///
    /// Cost: a parse of the expression.
    pub fn constant(&self) -> Option<FoldedConstant> {
        let select = self.select()?;
        select
            .single_expression()?
            .val
            .as_deref()?
            .node
            .as_ref()?
            .folded_constant()
    }

    /// Whether a condition, like that of an `IF` or `WHILE`, holds, if it is a constant, see
    /// [`Self::constant`]: `true` only if it is `true`, and `false` if it is `false` or `NULL`
    /// ([`exec_stmt_if`]). `None` for any other expression.
    ///
    /// Cost: a parse of the expression, unless it has a character of an operator other than
    /// `-` ([`scan.l`]), a string or a parameter, like most conditions do: a boolean or `NULL`
    /// constant has none of them.
    ///
    /// [`exec_stmt_if`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2534
    /// [`scan.l`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L367
    pub fn constant_condition(&self) -> Option<bool> {
        const SKIPPED: [char; 18] = [
            '~', '!', '@', '#', '^', '&', '|', '`', '?', '+', '*', '/', '%', '<', '>', '=', '\'',
            '$',
        ];
        if self.query.contains(SKIPPED) {
            return None;
        }
        match self.constant()? {
            FoldedConstant::Bool(value) => Some(value),
            FoldedConstant::Null => Some(false),
            _ => None,
        }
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
        let target = query
            .get(..usize::try_from(equals.start).ok()?)?
            .trim_matches(Whitespace::CHARS);
        let value = query.get(usize::try_from(equals.end).ok()?..)?;
        Some((target, value))
    }

    /// The pragmas of plpgsql_check that the expression gives, if it is one, see
    /// [`SelectStmt::plpgsql_check_pragmas`](crate::protobuf::SelectStmt::plpgsql_check_pragmas):
    /// any expression or statement that Postgres parses as a `SELECT`, like the query of a
    /// `PERFORM` (`perform`), `SELECT plpgsql_check_pragma('…') INTO aux`, or the default of
    /// `aux int := plpgsql_check_pragma('disable:extra_warnings')` ([`ExprGetQuery`]). Not an
    /// assignment, which Postgres parses as a `PLAssignStmt`.
    ///
    /// Cost: parsing the query of an expression that mentions `pragma`.
    ///
    /// [`ExprGetQuery`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L1331
    pub fn plpgsql_check_pragmas(&self, perform: bool) -> Option<Vec<String>> {
        // A pragma is a short call or string, so most queries are told apart without a parse.
        if RAW_PARSE_PLPGSQL_ASSIGN.contains(&self.parse_mode)
            || !self
                .query
                .as_bytes()
                .windows("pragma".len())
                .any(|word| word.eq_ignore_ascii_case(b"pragma"))
        {
            return None;
        }
        let query = if self.is_statement() {
            crate::parse(&self.query)
        } else {
            crate::parse(&format!("SELECT {}", self.value()?))
        };
        match query.ok()?.into_root()? {
            crate::NodeEnum::SelectStmt(select) => Some(
                select
                    .plpgsql_check_pragmas(perform)?
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            ),
            _ => None,
        }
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

    /// Expressions and assignments parse as the `SELECT` of their value, statements as they are.
    #[test]
    fn statements_of_expressions() {
        let result = parse_plpgsql(
            "create function f(a int) returns int language plpgsql as $$
            declare
              x int := a + 1;
            begin
              x := x * 2;
              insert into t values (x) returning x into x;
              return x + 1;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let statements: Vec<_> = function
            .expressions()
            .map(|expr| expr.statement().unwrap().deparse().unwrap())
            .collect();
        assert_eq!(
            statements,
            [
                "SELECT a + 1",
                "SELECT x * 2",
                "INSERT INTO t VALUES (x) RETURNING x",
                "SELECT x + 1"
            ]
        );
    }

    #[test]
    fn string_constants() {
        let result = parse_plpgsql(
            r"create function f(t text) returns void language plpgsql as $f$
            begin
              execute 'select ''a''';
              execute E'select \'b\'';
              execute U&'select !0063' uescape '!';
              execute $q$select 'd'$q$;
              execute 'select '
                'e' /* continued */;
              execute 'select ' || t;
              execute 'select 1'::text;
              execute format('select %L', t);
              execute t;
            end $f$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let constants: Vec<_> = function
            .statements()
            .filter_map(|stmt| stmt.dynamic_query())
            .map(|query| query.string_constant())
            .collect();
        assert_eq!(
            constants,
            [
                Some("select 'a'".to_owned()),
                Some("select 'b'".to_owned()),
                Some("select c".to_owned()),
                Some("select 'd'".to_owned()),
                Some("select e".to_owned()),
                None,
                None,
                None,
                None,
            ]
        );
    }

    #[test]
    fn empty_queries_are_constants_without_a_statement() {
        let result = parse_plpgsql(
            "create function f(t text) returns void language plpgsql as $f$
            begin
              execute '';
              execute ' -- only a comment
              ';
              execute '/* only a comment */ ;';
              execute 'select 1';
              execute '' || t;
              execute 'not sql';
            end $f$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let empty: Vec<_> = function
            .statements()
            .filter_map(|stmt| stmt.dynamic_query())
            .map(|query| query.is_empty_query())
            .collect();
        assert_eq!(empty, [true, true, true, false, false, false]);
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

    /// `\u{85}` is whitespace to Rust but an identifier character to Postgres, so it stays in the
    /// target.
    #[test]
    fn non_ascii_whitespace_stays_in_the_target() {
        let result =
            parse_plpgsql("do $$ declare x\u{85} int; begin x\u{85} := 1; end $$").unwrap();
        let function = result.function().unwrap();
        let assignments: Vec<_> = function
            .expressions()
            .filter_map(|expr| expr.assignment())
            .collect();
        assert_eq!(assignments, [("x\u{85}", " 1")]);
    }

    #[test]
    fn pragmas_in_expressions() {
        let result = parse_plpgsql(
            "create function f() returns void language plpgsql as $$
            declare
              aux int := plpgsql_check_pragma('disable:extra_warnings', 'disable:check');
              s text := 'pragma:disable:check';
            begin
              perform plpgsql_check_pragma('enable:check');
              perform 'PRAGMA:disable:other_warnings';
              perform pragmatic();
              aux := plpgsql_check_pragma('disable:check');
              select plpgsql_check_pragma('disable:other_warnings') into aux;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let pragmas: Vec<_> = function
            .expressions()
            .map(|expr| expr.plpgsql_check_pragmas(expr.is_statement()))
            .collect();
        let owned = |pragmas: &[&str]| Some(pragmas.iter().map(|p| p.to_string()).collect());
        assert_eq!(
            pragmas,
            [
                owned(&["disable:extra_warnings", "disable:check"]),
                // A string is a pragma only in a `PERFORM`.
                None,
                owned(&["enable:check"]),
                owned(&["disable:other_warnings"]),
                None,
                // Postgres parses an assignment as a `PLAssignStmt`, which isn't a pragma.
                None,
                owned(&["disable:other_warnings"]),
            ]
        );
    }

    /// The shape of each expression's `SELECT`: its first clause, the columns it returns at
    /// least, and the label of a single expression.
    #[test]
    fn selects_of_expressions() {
        let result = parse_plpgsql(
            "create function f(a int) returns refcursor language plpgsql as $$
            declare
              x int := 1, 2;
              c cursor (k int, l int) for select k, l;
            begin
              x := 10 y;
              x := count(*) from pg_class;
              if x = 10 and then x := x; end if;
              case x when 1, 2 then null; else null; end case;
              open c(k := 1, l := 2);
              select 1 into x;
              return 'c';
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let arguments: Vec<_> = function
            .statements()
            .filter_map(|stmt| stmt.cursor_arguments())
            .map(|expr| expr.query.as_str())
            .collect();
        assert_eq!(arguments, ["1 AS k, 2 AS l"]);
        assert!(function.returns_refcursor());
        let selects: Vec<_> = function
            .expressions()
            .map(|expr| {
                let select = expr.select();
                (
                    expr.query.as_str(),
                    select.as_ref().and_then(|select| select.query_clause()),
                    select.as_ref().map(|select| select.columns_min()),
                    select
                        .as_ref()
                        .and_then(|select| select.single_expression())
                        .map(|target| target.name.clone()),
                )
            })
            .collect();
        assert_eq!(
            selects,
            [
                ("1, 2", None, Some(2), None),
                ("select k, l", None, Some(2), None),
                ("x := 10 y", None, Some(1), Some("y".into())),
                ("x := count(*) from pg_class", Some("FROM"), Some(1), None),
                ("x = 10 and", None, Some(1), Some("and".into())),
                ("x := x", None, Some(1), Some("".into())),
                ("x", None, Some(1), Some("".into())),
                // PL/pgSQL tests the value of a simple `CASE`, in a variable it adds, with `IN`.
                (
                    "\"__Case__Variable_7__\" IN (1, 2)",
                    None,
                    Some(1),
                    Some("".into())
                ),
                // The arguments of a cursor are a select list.
                ("1 AS k, 2 AS l", None, Some(2), None),
                // The `INTO` of a statement isn't in its query.
                ("select 1", None, Some(1), Some("".into())),
                ("'c'", None, Some(1), Some("".into())),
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
