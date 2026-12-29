use crate::{
    NodeEnum, QualifiedName,
    protobuf::{DropBehavior, DropStmt, ObjectType},
};

impl DropStmt {
    /// The triggers that `DROP TRIGGER` drops: the name of each, with the name of its table.
    /// Each object is the name of the table followed by that of the trigger ([`DROP TRIGGER`]).
    /// None for a statement that drops something else.
    ///
    /// [`DROP TRIGGER`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6960
    pub fn triggers(&self) -> impl Iterator<Item = (&str, QualifiedName<'_>)> {
        let objects = match self.remove_type() {
            ObjectType::ObjectTrigger => self.objects.as_slice(),
            _ => &[],
        };
        objects
            .iter()
            .filter_map(|object| match object.node.as_ref()? {
                NodeEnum::List(names) => {
                    let (trigger, table) = names.items.split_last()?;
                    Some((trigger.string_value()?, QualifiedName::of(table)?))
                }
                _ => None,
            })
    }

    /// The relations that `DROP TABLE`, `DROP VIEW`, `DROP MATERIALIZED VIEW`,
    /// `DROP FOREIGN TABLE` or `DROP SEQUENCE` drops, by name ([`RemoveRelations`]), with their
    /// triggers. None for a statement that drops something else.
    ///
    /// [`RemoveRelations`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L1547
    pub fn relations(&self) -> impl Iterator<Item = QualifiedName<'_>> {
        let objects = if self.remove_type().is_relation() {
            self.objects.as_slice()
        } else {
            &[]
        };
        objects
            .iter()
            .filter_map(|object| match object.node.as_ref()? {
                NodeEnum::List(names) => QualifiedName::of(&names.items),
                _ => None,
            })
    }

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

    fn triggers(sql: &str) -> Vec<(String, Option<String>, String)> {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::DropStmt(drop) => drop
                .triggers()
                .map(|(trigger, table)| {
                    (
                        trigger.to_owned(),
                        table.schema.map(str::to_owned),
                        table.name.to_owned(),
                    )
                })
                .collect(),
            _ => panic!("Expected DropStmt"),
        }
    }

    #[test]
    fn dropped_triggers() {
        assert_eq!(
            triggers("drop trigger trg on t"),
            [("trg".to_owned(), None, "t".to_owned())]
        );
        assert_eq!(
            triggers("drop trigger if exists trg on s.t cascade"),
            [("trg".to_owned(), Some("s".to_owned()), "t".to_owned())]
        );
        assert_eq!(triggers("drop policy p on t"), []);
        assert_eq!(triggers("drop table t"), []);
    }

    fn relations(sql: &str) -> Vec<(Option<String>, String)> {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::DropStmt(drop) => drop
                .relations()
                .map(|name| (name.schema.map(str::to_owned), name.name.to_owned()))
                .collect(),
            _ => panic!("Expected DropStmt"),
        }
    }

    #[test]
    fn dropped_relations() {
        assert_eq!(
            relations("drop table if exists t, s.u cascade"),
            [
                (None, "t".to_owned()),
                (Some("s".to_owned()), "u".to_owned())
            ]
        );
        assert_eq!(relations("drop view v"), [(None, "v".to_owned())]);
        assert_eq!(relations("drop trigger trg on t"), []);
        assert_eq!(relations("drop type t"), []);
    }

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
