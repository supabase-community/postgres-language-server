use crate::{
    NodeEnum,
    protobuf::{DefElem, DoStmt},
};

impl NodeEnum {
    /// The body of a `CREATE FUNCTION` or `DO` statement that is a string, in any language: not
    /// a `BEGIN ATOMIC` or `RETURN` body, which is in the tree, nor the object file of a C
    /// function.
    pub fn string_body(&self) -> Option<&str> {
        match self {
            NodeEnum::CreateFunctionStmt(create_fn) if create_fn.sql_body.is_none() => {
                create_fn.option_value("as")
            }
            NodeEnum::DoStmt(stmt) => stmt.option_value("as"),
            _ => None,
        }
    }

    /// [`Self::string_body`], to change it.
    pub fn string_body_mut(&mut self) -> Option<&mut String> {
        match self {
            NodeEnum::CreateFunctionStmt(create_fn) if create_fn.sql_body.is_none() => {
                create_fn.option_value_mut("as")
            }
            NodeEnum::DoStmt(stmt) => stmt.option_value_mut("as"),
            _ => None,
        }
    }
}

impl DoStmt {
    /// The string value of an item, `language` or `as` with the body. Like
    /// [`ExecuteDoStmt`], it reads the item with the name, the last one if there are several, which Postgres rejects.
    ///
    /// [`ExecuteDoStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L2084
    pub fn option_value(&self, name: &str) -> Option<&str> {
        match DefElem::find(&self.args, name)?
            .arg
            .as_deref()?
            .node
            .as_ref()?
        {
            NodeEnum::String(value) => Some(value.sval.as_str()),
            _ => None,
        }
    }

    /// [`Self::option_value`], to change the value.
    pub fn option_value_mut(&mut self, name: &str) -> Option<&mut String> {
        match DefElem::find_mut(&mut self.args, name)?
            .arg
            .as_deref_mut()?
            .node
            .as_mut()?
        {
            NodeEnum::String(value) => Some(&mut value.sval),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeEnum;

    #[test]
    fn option_values() {
        let Some(NodeEnum::DoStmt(mut stmt)) = crate::parse("do language plpgsql $$ begin end $$")
            .unwrap()
            .into_root()
        else {
            panic!("expected a DO statement");
        };

        assert_eq!(stmt.option_value("language"), Some("plpgsql"));
        assert_eq!(stmt.option_value("as"), Some(" begin end "));
        *stmt.option_value_mut("as").unwrap() = "begin null; end".to_owned();
        assert_eq!(stmt.option_value("as"), Some("begin null; end"));
    }

    #[test]
    fn string_bodies() {
        let body = |sql: &str| {
            let mut statement = crate::parse(sql).unwrap().into_root().unwrap();
            let body = statement.string_body().map(str::to_owned);
            assert_eq!(statement.string_body_mut().cloned(), body);
            body
        };

        assert_eq!(body("do $$ begin end $$").as_deref(), Some(" begin end "));
        assert_eq!(
            body("create function f() returns int language sql as 'select 1'").as_deref(),
            Some("select 1")
        );
        assert_eq!(
            body("create function f() returns int language sql return 1"),
            None
        );
        assert_eq!(body("select 1"), None);
    }
}
