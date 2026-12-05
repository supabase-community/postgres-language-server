use crate::{NodeEnum, NodeRef, protobuf::ParamRef};

impl NodeEnum {
    /// The `$n` parameters of the statement, in source order, if they are the values that whoever
    /// runs it passes, like the `USING` values of PL/pgSQL's `EXECUTE`. `None` if one of them
    /// stands for something else: those of a `PREPARE` are the parameters of the statement it
    /// prepares, and those of the `BEGIN ATOMIC` or `RETURN` body of a `CREATE FUNCTION` the
    /// function's ([`interpret_AS_clause`]). Also `None` for a statement with the parameter of a
    /// typed literal, which Postgres rejects, see
    /// [`TypeCast::literal_parameter`](crate::protobuf::TypeCast::literal_parameter).
    ///
    /// Cost: one walk over the tree.
    ///
    /// [`interpret_AS_clause`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L873
    pub fn passed_parameters(&self) -> Option<Vec<&ParamRef>> {
        let mut parameters = Vec::new();
        for node in self.iter() {
            match node {
                NodeRef::ParamRef(param) => parameters.push(param),
                NodeRef::PrepareStmt(_) | NodeRef::CreateFunctionStmt(_) => return None,
                NodeRef::TypeCast(cast) if cast.literal_parameter().is_some() => return None,
                _ => {}
            }
        }
        Some(parameters)
    }
}

#[cfg(test)]
mod tests {
    fn passed_parameters(sql: &str) -> Option<Vec<i32>> {
        let root = crate::parse(sql).unwrap().into_root().unwrap();
        root.passed_parameters()
            .map(|parameters| parameters.iter().map(|param| param.number).collect())
    }

    #[test]
    fn parameters_of_queries_and_commands() {
        assert_eq!(
            passed_parameters("select $2, '$3' from t where a = $1"),
            Some(vec![2, 1])
        );
        assert_eq!(
            passed_parameters("insert into t values ($1) returning $2"),
            Some(vec![1, 2])
        );
        assert_eq!(passed_parameters("select 1"), Some(vec![]));
    }

    #[test]
    fn parameters_that_stand_for_others() {
        assert_eq!(passed_parameters("prepare p as select $1"), None);
        assert_eq!(
            passed_parameters("create function f(int) returns int return $1"),
            None
        );
        assert_eq!(
            passed_parameters("create function f(int) returns int begin atomic select $1; end"),
            None
        );
        assert_eq!(passed_parameters("select timestamp $1"), None);
        // Also with a string body, where `$1` is a part of the constant.
        assert_eq!(
            passed_parameters("create function f(int) returns int as 'select $1' language sql"),
            None
        );
    }
}
