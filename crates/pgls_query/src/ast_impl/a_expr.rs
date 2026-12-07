use crate::protobuf::{AExpr, AExprKind};

impl AExpr {
    /// Whether the expression is the operator `||`, also written `OPERATOR(pg_catalog.||)`.
    pub fn is_concatenation(&self) -> bool {
        if self.kind() != AExprKind::AexprOp {
            return false;
        }
        match self.name.as_slice() {
            [op] => op.string_value() == Some("||"),
            [schema, op] => {
                schema.string_value() == Some("pg_catalog") && op.string_value() == Some("||")
            }
            _ => false,
        }
    }
}
