use crate::{
    NodeEnum, QualifiedName,
    protobuf::{DropStmt, ObjectType},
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
}
