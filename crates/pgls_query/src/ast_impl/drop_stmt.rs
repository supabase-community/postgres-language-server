use crate::{
    NodeEnum,
    protobuf::{DropBehavior, DropStmt, ObjectType},
};

impl DropStmt {
    /// The schemas that a `DROP SCHEMA ... CASCADE` drops along with the objects in them
    /// ([`RemoveObjects`]). None for other statements: without `CASCADE`, Postgres rejects the
    /// drop of a schema that has objects ([`reportDependentObjects`]).
    ///
    /// [`RemoveObjects`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/dropcmds.c#L53
    /// [`reportDependentObjects`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/dependency.c#L1150
    pub fn cascaded_schemas(&self) -> impl Iterator<Item = &str> {
        let cascades = self.remove_type() == ObjectType::ObjectSchema
            && self.behavior() == DropBehavior::DropCascade;
        self.objects
            .iter()
            .filter(move |_| cascades)
            .filter_map(|object| match &object.node {
                Some(NodeEnum::String(name)) => Some(name.sval.as_str()),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeEnum;

    fn cascaded(sql: &str) -> Vec<String> {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::DropStmt(drop) => drop.cascaded_schemas().map(str::to_string).collect(),
            _ => panic!("expected a DROP: {sql}"),
        }
    }

    #[test]
    fn cascaded_schemas() {
        assert_eq!(cascaded("drop schema if exists a, b cascade"), ["a", "b"]);
        assert!(cascaded("drop schema a").is_empty());
        assert!(cascaded("drop schema a restrict").is_empty());
        assert!(cascaded("drop table a cascade").is_empty());
    }
}
