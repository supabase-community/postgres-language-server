use crate::queries::{Query, QueryResult, nodes_of_kinds};

use super::QueryTryFrom;

#[derive(Debug)]
pub struct ParameterMatch<'a> {
    pub(crate) node: tree_sitter::Node<'a>,
}

impl ParameterMatch<'_> {
    pub fn get_path(&self, sql: &str) -> String {
        self.node
            .utf8_text(sql.as_bytes())
            // A node of `sql` is UTF-8, unless the tree is stale.
            .unwrap_or_default()
            .to_string()
    }

    pub fn get_range(&self) -> tree_sitter::Range {
        self.node.range()
    }

    pub fn get_byte_range(&self) -> std::ops::Range<usize> {
        let range = self.node.range();
        range.start_byte..range.end_byte
    }
}

impl<'a> TryFrom<&'a QueryResult<'a>> for &'a ParameterMatch<'a> {
    type Error = String;

    fn try_from(q: &'a QueryResult<'a>) -> Result<Self, Self::Error> {
        match q {
            QueryResult::Parameter(r) => Ok(r),

            _ => Err("Invalid QueryResult type".into()),
        }
    }
}

impl<'a> QueryTryFrom<'a> for ParameterMatch<'a> {
    type Ref = &'a ParameterMatch<'a>;
}

impl<'a> Query<'a> for ParameterMatch<'a> {
    fn execute(root_node: tree_sitter::Node<'a>, _stmt: &'a str) -> Vec<QueryResult<'a>> {
        nodes_of_kinds(root_node, &["object_reference", "parameter"])
            .into_iter()
            .map(|node| QueryResult::Parameter(ParameterMatch { node }))
            .collect()
    }
}
