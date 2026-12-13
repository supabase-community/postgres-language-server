use crate::{
    NodeEnum,
    protobuf::{AExprKind, Node},
};

/// How many operands [`Node::string_operands`] collects at most. The parser nests an operator
/// per operand, and libpg_query stops at a depth of 1000, so more aren't parsed.
const STRING_OPERANDS_MAX: usize = 10_000;

impl Node {
    /// The value of a `String` node.
    pub fn string_value(&self) -> Option<&str> {
        match self.node.as_ref()? {
            NodeEnum::String(value) => Some(&value.sval),
            _ => None,
        }
    }

    /// The values of a list of `String` nodes, e.g. `["public", "users"]`. `None` if a node is not
    /// a string.
    pub fn string_values(nodes: &[Node]) -> Option<Vec<String>> {
        nodes
            .iter()
            .map(|node| node.string_value().map(str::to_owned))
            .collect()
    }

    /// The expressions whose strings the value of the expression has in it as they are, left to
    /// right: the operands of the `||` operators that build it, like `'select '`, `name` and
    /// `';'` of `'select ' || name || ';'`, or the expression itself if it is none of the
    /// expressions below. The arguments that a call of `format()` with a literal format string
    /// inserts with `%s` are operands too, like `name` of `format('select %s', name)`, those of
    /// `upper`, `lower`, `concat` and `concat_ws` (see [`FuncCall::string_arguments`]), the
    /// values of `COALESCE`, `GREATEST` and `LEAST`, the results of `CASE` (not its conditions),
    /// the first argument of `NULLIF` and the expression of `COLLATE`, like plpgsql_check follows
    /// them for SQL injection ([`plpgsql_check_is_sql_injection_vulnerable`]). An unqualified
    /// function is taken to be the built-in one, see [`FuncCall::format_string`]. Parentheses
    /// don't count; other operators, functions and casts end the walk.
    ///
    /// [`FuncCall::format_string`]: crate::protobuf::FuncCall::format_string
    /// [`FuncCall::string_arguments`]: crate::protobuf::FuncCall::string_arguments
    /// [`plpgsql_check_is_sql_injection_vulnerable`]: https://github.com/okbob/plpgsql_check/blob/24511180cb5c23c640eabc9be99f282213dc055c/src/expr_walk.c#L1211
    pub fn string_operands(&self) -> Vec<&Node> {
        let mut operands = Vec::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if operands.len() + stack.len() > STRING_OPERANDS_MAX {
                tracing::warn!("stopped at {STRING_OPERANDS_MAX} operands of a string");
                break;
            }
            match &node.node {
                Some(NodeEnum::AExpr(expr)) if expr.is_concatenation() => {
                    stack.extend(expr.rexpr.as_deref());
                    stack.extend(expr.lexpr.as_deref());
                }
                Some(NodeEnum::AExpr(expr)) if expr.kind() == AExprKind::AexprNullif => {
                    stack.extend(expr.lexpr.as_deref());
                }
                Some(NodeEnum::FuncCall(call)) => {
                    if let Some(arguments) = call.string_arguments() {
                        stack.extend(arguments.iter().rev());
                        continue;
                    }
                    let (Some(format), Some(arguments)) =
                        (call.format_string(), call.format_arguments())
                    else {
                        operands.push(node);
                        continue;
                    };
                    let unquoted = format.check(Some(arguments.len())).unquoted;
                    stack.extend(
                        arguments
                            .iter()
                            .zip(unquoted)
                            .rev()
                            .filter_map(|(argument, unquoted)| unquoted.then_some(argument)),
                    );
                }
                Some(NodeEnum::CoalesceExpr(coalesce)) => stack.extend(coalesce.args.iter().rev()),
                Some(NodeEnum::MinMaxExpr(minmax)) => stack.extend(minmax.args.iter().rev()),
                Some(NodeEnum::CaseExpr(case)) => {
                    stack.extend(case.defresult.as_deref());
                    stack.extend(case.args.iter().rev().filter_map(|when| match &when.node {
                        Some(NodeEnum::CaseWhen(when)) => when.result.as_deref(),
                        _ => None,
                    }));
                }
                Some(NodeEnum::CollateClause(collate)) => stack.extend(collate.arg.as_deref()),
                _ => operands.push(node),
            }
        }
        operands
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeEnum, protobuf::Node};

    /// The first word of each operand of the string of `select <expr>`, see
    /// [`Node::string_operands`], from its location: an operator's for an operator.
    fn operands(expr: &str) -> Vec<String> {
        let sql = format!("select {expr}");
        let NodeEnum::SelectStmt(select) = crate::parse(&sql).unwrap().into_root().unwrap() else {
            panic!("Expected SelectStmt");
        };
        let Some(NodeEnum::ResTarget(target)) = &select.target_list[0].node else {
            panic!("Expected ResTarget");
        };
        let value: &Node = target.val.as_deref().unwrap();
        value
            .string_operands()
            .into_iter()
            .map(|node| {
                let location = match node.node.as_ref().unwrap() {
                    NodeEnum::AConst(node) => node.location,
                    NodeEnum::ColumnRef(node) => node.location,
                    NodeEnum::ParamRef(node) => node.location,
                    NodeEnum::FuncCall(node) => node.location,
                    NodeEnum::AExpr(node) => node.location,
                    NodeEnum::TypeCast(node) => node.location,
                    node => panic!("unexpected operand {node:?}"),
                };
                let rest = &sql[usize::try_from(location).unwrap()..];
                rest.split_whitespace().next().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn string_operands() {
        assert_eq!(
            operands("'select' || (a || $1) || f(c || d) || e operator(pg_catalog.||) ';'"),
            ["'select'", "a", "$1)", "f(c", "e", "';'"]
        );
        assert_eq!(operands("a"), ["a"]);
        assert_eq!(
            operands("'x' || format('%s %I %s', b, c, d || $1) || format(e, f)"),
            ["'x'", "b,", "d", "$1)", "format(e,"]
        );
        assert_eq!(
            operands("format('%s', variadic array['a']) || format('%s', variadic array[b])"),
            ["'a'])", "format('%s',"]
        );
        assert_eq!(operands("a + b"), ["+"]);
        assert_eq!(operands("a operator(app.||) b"), ["operator(app.||)"]);
        assert_eq!(
            operands(
                "upper(a) || lower(concat(b, concat_ws(c, d))) || coalesce(e, f) || greatest(g, h) \
                 || least(i) || nullif(j, k) || (l collate \"C\")"
            ),
            [
                "a)", "b,", "c,", "d)))", "e,", "f)", "g,", "h)", "i)", "j,", "l"
            ]
        );
        assert_eq!(
            operands("case when a then b when c then d else e end || case f when g then h end"),
            ["b", "d", "e", "h"]
        );
        assert_eq!(
            operands("m::text || initcap(n) || app.upper(o)"),
            ["::text", "initcap(n)", "app.upper(o)"]
        );
    }
}
