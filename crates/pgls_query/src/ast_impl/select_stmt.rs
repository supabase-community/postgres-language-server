use crate::NodeEnum;
use crate::protobuf::{IntoClause, Node, ResTarget, SelectStmt, SetOperation, a_const};

/// How many arms of a chain of set operations, like `select 1 union select 2 union ...`, are
/// followed to the left-most select. Postgres transforms the chain recursively, and fails with
/// its stack depth limit long before a hundred thousand arms.
const SET_OPERATION_ARMS_MAX: usize = 100_000;

impl SelectStmt {
    /// `sql` parsed, if it is a single `SELECT`.
    pub fn parse(sql: &str) -> Option<SelectStmt> {
        match crate::parse(sql).ok()?.into_root()? {
            NodeEnum::SelectStmt(select) => Some(*select),
            _ => None,
        }
    }

    /// The left-most select of a chain of set operations, whose columns name those of the chain
    /// and which holds its `INTO`, or the select itself. `None` after [`SET_OPERATION_ARMS_MAX`]
    /// arms.
    pub fn leftmost(&self) -> Option<&SelectStmt> {
        let mut select = self;
        for _ in 0..SET_OPERATION_ARMS_MAX {
            if select.op() == SetOperation::SetopNone {
                return Some(select);
            }
            select = select.larg.as_deref()?;
        }
        tracing::warn!(
            "stopped looking for the left-most select after {SET_OPERATION_ARMS_MAX} set operations"
        );
        None
    }

    /// The `INTO` of `SELECT ... INTO`, which makes the statement create a table. In a set
    /// operation like `select 1 into t union select 2`, it is on the left-most select
    /// ([`transformOptionalSelectInto`]), not in the [`SelectStmt::into_clause`] of the statement.
    ///
    /// [`transformOptionalSelectInto`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L273
    pub fn into_clause_of_query(&self) -> Option<&IntoClause> {
        self.leftmost()?.into_clause.as_deref()
    }

    /// The first clause of a select that makes it read or group rows, by its keyword: `FROM`,
    /// `DISTINCT`, `GROUP BY` or `HAVING`. In the `SELECT` of a PL/pgSQL expression
    /// ([`PLpgSqlExpr::select`]), such a clause makes the expression a query, like plpgsql_check
    /// tells them apart ([`is_pure_expr`]). `None` for other selects, and for a set operation,
    /// `WITH` and `VALUES`, which a PL/pgSQL expression can't be.
    ///
    /// [`PLpgSqlExpr::select`]: crate::protobuf::PLpgSqlExpr::select
    /// [`is_pure_expr`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L1130
    pub fn query_clause(&self) -> Option<&'static str> {
        if self.op() != SetOperation::SetopNone
            || self.with_clause.is_some()
            || !self.values_lists.is_empty()
        {
            return None;
        }
        let clauses = [
            (!self.distinct_clause.is_empty(), "DISTINCT"),
            (!self.from_clause.is_empty(), "FROM"),
            (!self.group_clause.is_empty(), "GROUP BY"),
            (self.having_clause.is_some(), "HAVING"),
        ];
        clauses
            .into_iter()
            .find_map(|(present, keyword)| present.then_some(keyword))
    }

    /// The select-list entry of a select that is a single expression, like `SELECT a + 1`: one
    /// entry that isn't a `*`, and no other clause. `None` for any other select.
    pub fn single_expression(&self) -> Option<&ResTarget> {
        let clauses = [
            self.op() != SetOperation::SetopNone,
            self.with_clause.is_some(),
            !self.values_lists.is_empty(),
            self.into_clause.is_some(),
            !self.distinct_clause.is_empty(),
            !self.from_clause.is_empty(),
            self.where_clause.is_some(),
            !self.group_clause.is_empty(),
            self.having_clause.is_some(),
            !self.window_clause.is_empty(),
            !self.sort_clause.is_empty(),
            self.limit_count.is_some(),
            self.limit_offset.is_some(),
            !self.locking_clause.is_empty(),
        ];
        if clauses.into_iter().any(|present| present) {
            return None;
        }
        let [target] = self.target_list.as_slice() else {
            return None;
        };
        match &target.node {
            Some(NodeEnum::ResTarget(target)) if !target.is_star() => Some(target),
            _ => None,
        }
    }

    /// How many columns the select returns at least: the entries of its select list that aren't
    /// a `*`, which can expand to no column at all.
    pub fn columns_min(&self) -> usize {
        self.target_list
            .iter()
            .filter(|target| match &target.node {
                Some(NodeEnum::ResTarget(target)) => !target.is_star(),
                _ => false,
            })
            .count()
    }

    /// The values of a `SELECT` that has nothing but a select list without names, like the
    /// `SELECT x > 0` that Postgres parses a PL/pgSQL expression as. `None` for any other
    /// `SELECT`.
    pub fn select_list_values(&self) -> Option<Vec<&Node>> {
        self.select_list()?
            .into_iter()
            .map(|target| {
                if target.name.is_empty() {
                    target.val.as_deref()
                } else {
                    None
                }
            })
            .collect()
    }

    /// The entries of a `SELECT` that has nothing but a select list, like the `SELECT 1 AS a, 2
    /// AS b` that PL/pgSQL builds of the named arguments of a cursor. `None` for any other
    /// `SELECT`.
    pub fn select_list(&self) -> Option<Vec<&ResTarget>> {
        let only_a_select_list = self.op() == SetOperation::SetopNone
            && self.distinct_clause.is_empty()
            && self.into_clause.is_none()
            && self.from_clause.is_empty()
            && self.where_clause.is_none()
            && self.group_clause.is_empty()
            && self.having_clause.is_none()
            && self.window_clause.is_empty()
            && self.values_lists.is_empty()
            && self.sort_clause.is_empty()
            && self.limit_offset.is_none()
            && self.limit_count.is_none()
            && self.locking_clause.is_empty()
            && self.with_clause.is_none();
        if !only_a_select_list {
            return None;
        }
        self.target_list
            .iter()
            .map(|target| match target.node.as_ref()? {
                NodeEnum::ResTarget(target) => Some(&**target),
                _ => None,
            })
            .collect()
    }

    /// Whether the query is a pragma of the plpgsql_check extension in a PL/pgSQL body: its first
    /// column is a call of a function named `plpgsql_check_pragma` in any schema, or, in a
    /// `PERFORM`, a string constant that starts with `pragma:` after spaces, in any case
    /// ([`plch_apply_inline_pragmas`]). `perform` tells whether the query is that of a `PERFORM`.
    ///
    /// [`plch_apply_inline_pragmas`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L1189
    pub fn is_plpgsql_check_pragma(&self, perform: bool) -> bool {
        self.plpgsql_check_pragmas(perform).is_some()
    }

    /// The pragmas of plpgsql_check that the query gives, if it is a pragma, see
    /// [`Self::is_plpgsql_check_pragma`]: the string constants among the arguments of
    /// `plpgsql_check_pragma`, like `disable:check`, or what follows `pragma:` in the string of a
    /// `PERFORM`. Arguments that aren't string constants give none, like in plpgsql_check.
    pub fn plpgsql_check_pragmas(&self, perform: bool) -> Option<Vec<&str>> {
        let Some(NodeEnum::ResTarget(target)) = self
            .target_list
            .first()
            .and_then(|target| target.node.as_ref())
        else {
            return None;
        };
        fn string(node: Option<&NodeEnum>) -> Option<&str> {
            match node {
                Some(NodeEnum::AConst(constant)) => match &constant.val {
                    Some(a_const::Val::Sval(value)) => Some(value.sval.as_str()),
                    _ => None,
                },
                _ => None,
            }
        }
        match target.val.as_deref().and_then(|val| val.node.as_ref()) {
            Some(NodeEnum::FuncCall(call))
                if call.funcname.last().and_then(|name| name.string_value())
                    == Some("plpgsql_check_pragma") =>
            {
                Some(
                    call.args
                        .iter()
                        .filter_map(|arg| string(arg.node.as_ref()))
                        .collect(),
                )
            }
            node @ Some(NodeEnum::AConst(_)) if perform => {
                let value = string(node)?.trim_start_matches(' ');
                value
                    .get(.."pragma:".len())
                    .filter(|prefix| prefix.eq_ignore_ascii_case("pragma:"))?;
                Some(vec![value.get("pragma:".len()..)?])
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeEnum;

    fn is_pragma(sql: &str, perform: bool) -> bool {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::SelectStmt(select) => select.is_plpgsql_check_pragma(perform),
            _ => panic!("Expected SelectStmt"),
        }
    }

    #[test]
    fn plpgsql_check_pragmas() {
        assert!(is_pragma(
            "select plpgsql_check_pragma('disable:check')",
            false
        ));
        assert!(is_pragma(
            "select ext.plpgsql_check_pragma('type: r (a int)')",
            true
        ));
        assert!(is_pragma("select '  PRAGMA:disable:check'", true));
        // Only `PERFORM` takes a string constant.
        assert!(!is_pragma("select 'pragma:disable:check'", false));
        assert!(!is_pragma("select 'disable:check'", true));
        assert!(!is_pragma("select 1, plpgsql_check_pragma('x')", true));
        assert!(!is_pragma("select f('pragma:x')", true));
    }

    fn pragmas(sql: &str, perform: bool) -> Option<Vec<String>> {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::SelectStmt(select) => select
                .plpgsql_check_pragmas(perform)
                .map(|pragmas| pragmas.into_iter().map(str::to_owned).collect()),
            _ => panic!("Expected SelectStmt"),
        }
    }

    #[test]
    fn plpgsql_check_pragma_texts() {
        assert_eq!(
            pragmas(
                "select plpgsql_check_pragma('disable:check', 1, 'enable:extra_warnings')",
                true
            ),
            Some(vec!["disable:check".into(), "enable:extra_warnings".into()])
        );
        assert_eq!(
            pragmas("select '  PRAGMA:disable:check'", true),
            Some(vec!["disable:check".into()])
        );
        assert_eq!(
            pragmas("select plpgsql_check_pragma(x)", true),
            Some(vec![])
        );
        assert_eq!(pragmas("select 'pragma:disable:check'", false), None);
    }
}
