pub(crate) mod node_location;
pub(crate) mod token_kind;

#[cfg(test)]
mod tests {
    use crate::codegen::node_location::node_location;
    use pgls_query::NodeEnum;

    #[test]
    fn a_node_without_a_location_reports_none() {
        let node = NodeEnum::Boolean(pgls_query::protobuf::Boolean { boolval: true });
        assert_eq!(node_location(&node.to_ref()), None);
    }
}
