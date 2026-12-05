use crate::NodeEnum;
use crate::protobuf::{PLpgSqlExpr, Token, a_const};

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
        let NodeEnum::SelectStmt(select) =
            crate::parse(&format!("SELECT {value}")).ok()?.into_root()?
        else {
            return None;
        };
        let [target] = select.target_list.as_slice() else {
            return None;
        };
        let NodeEnum::ResTarget(target) = target.node.as_ref()? else {
            return None;
        };
        match target.val.as_deref()?.node.as_ref()? {
            NodeEnum::AConst(constant) => match constant.val.as_ref()? {
                a_const::Val::Sval(string) => Some(string.sval.clone()),
                _ => None,
            },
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
        let target = query.get(..usize::try_from(equals.start).ok()?)?.trim();
        let value = query.get(usize::try_from(equals.end).ok()?..)?;
        Some((target, value))
    }
}

#[cfg(test)]
mod tests {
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
}
