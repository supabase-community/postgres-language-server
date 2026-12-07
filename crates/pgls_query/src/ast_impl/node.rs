use crate::{NodeEnum, protobuf::Node};

/// How many operands [`Node::concatenation_operands`] collects at most. The parser nests an
/// operator per operand, and libpg_query stops at a depth of 1000, so more aren't parsed.
const CONCATENATION_OPERANDS_MAX: usize = 10_000;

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

    /// The operands of the `||` operators that build the value of the expression, left to right,
    /// like `'select ' `, `name` and `';'` of `'select ' || name || ';'`, or the expression itself
    /// if it isn't one. Parentheses don't count, other operators and functions end the walk.
    pub fn concatenation_operands(&self) -> Vec<&Node> {
        let mut operands = Vec::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if operands.len() + stack.len() > CONCATENATION_OPERANDS_MAX {
                tracing::warn!(
                    "stopped at {CONCATENATION_OPERANDS_MAX} operands of a concatenation"
                );
                break;
            }
            match &node.node {
                Some(NodeEnum::AExpr(expr)) if expr.is_concatenation() => {
                    stack.extend(expr.rexpr.as_deref());
                    stack.extend(expr.lexpr.as_deref());
                }
                _ => operands.push(node),
            }
        }
        operands
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeEnum, protobuf::Node};

    /// The first word of each operand of the concatenations of `select <expr>`, from its location:
    /// an operator's for an operator.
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
            .concatenation_operands()
            .into_iter()
            .map(|node| {
                let location = match node.node.as_ref().unwrap() {
                    NodeEnum::AConst(node) => node.location,
                    NodeEnum::ColumnRef(node) => node.location,
                    NodeEnum::ParamRef(node) => node.location,
                    NodeEnum::FuncCall(node) => node.location,
                    NodeEnum::AExpr(node) => node.location,
                    node => panic!("unexpected operand {node:?}"),
                };
                let rest = &sql[usize::try_from(location).unwrap()..];
                rest.split_whitespace().next().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn concatenation_operands() {
        assert_eq!(
            operands("'select' || (a || $1) || f(c || d) || e operator(pg_catalog.||) ';'"),
            ["'select'", "a", "$1)", "f(c", "e", "';'"]
        );
        assert_eq!(operands("a"), ["a"]);
        assert_eq!(operands("a + b"), ["+"]);
        assert_eq!(operands("a operator(app.||) b"), ["operator(app.||)"]);
    }
}
