use crate::*;

use protobuf::Node;
pub use protobuf::node::Node as NodeEnum;

pgls_query_macros::node_enum_codegen!();

impl NodeEnum {
    pub fn deparse(&self) -> Result<std::string::String> {
        crate::deparse(&protobuf::ParseResult {
            version: crate::bindings::PG_VERSION_NUM as i32,
            stmts: vec![protobuf::RawStmt {
                stmt: Some(Box::new(Node {
                    node: Some(self.clone()),
                })),
                stmt_location: 0,
                stmt_len: 0,
            }],
        })
    }

    pub fn nodes(&self) -> Vec<NodeRef<'_>> {
        self.iter().collect()
    }

    pub fn iter(&self) -> NodeRefIterator<'_> {
        NodeRefIterator::new(self.to_ref())
    }

    pub fn iter_mut(&mut self) -> NodeMutIterator {
        NodeMutIterator::new(self.to_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every element of a `Vec<Node>` takes the size of the largest variant, and most nodes are
    /// `String`s of 24 bytes. If this fails after a libpg_query upgrade, add the fields of `Node`
    /// whose messages are larger than 40 bytes to `boxed_nodes.txt` and regenerate `protobuf.rs`.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn large_nodes_are_boxed() {
        assert!(size_of::<NodeEnum>() <= 48, "{}", size_of::<NodeEnum>());
        assert_eq!(size_of::<Node>(), size_of::<NodeEnum>());
    }
}
