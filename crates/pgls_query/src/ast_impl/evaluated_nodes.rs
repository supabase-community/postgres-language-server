use crate::{NodeEnum, NodeRef, QualifiedName};

impl NodeEnum {
    /// The nodes of the statement that Postgres evaluates when it runs the statement, like the
    /// values and the `WHERE` of an `INSERT`, the arguments of a `CALL` or the query of
    /// `CREATE TABLE AS`. It stores the expressions of other statements for later without
    /// evaluating them: the defaults, checks and generated columns of `CREATE TABLE` and
    /// `CREATE DOMAIN`, the expressions of an index, the query of a view or a rule, the
    /// expressions of a policy, the function of a trigger and the body of a function. Of an
    /// `ALTER TABLE`, only the subcommands that evaluate their expressions on the table's rows,
    /// see [`AlterTableCmd::evaluates_on_rows`](crate::protobuf::AlterTableCmd::evaluates_on_rows).
    ///
    /// Cost: a step per node, like [`Self::iter`].
    pub fn evaluated_nodes(&self) -> impl Iterator<Item = NodeRef<'_>> {
        let stores = matches!(
            self,
            NodeEnum::CreateStmt(_)
                | NodeEnum::CreateDomainStmt(_)
                | NodeEnum::IndexStmt(_)
                | NodeEnum::ViewStmt(_)
                | NodeEnum::RuleStmt(_)
                | NodeEnum::CreatePolicyStmt(_)
                | NodeEnum::AlterPolicyStmt(_)
                | NodeEnum::CreateTrigStmt(_)
                | NodeEnum::CreateFunctionStmt(_)
                | NodeEnum::AlterTableStmt(_)
        );
        let statement = (!stores).then(|| self.to_ref());
        let commands = self
            .alter_table_commands()
            .filter(|cmd| cmd.evaluates_on_rows())
            .map(|cmd| cmd.to_ref());
        statement
            .into_iter()
            .chain(commands)
            .flat_map(|part| part.iter())
    }

    /// The names of the functions that the statement calls when it runs, see
    /// [`Self::evaluated_nodes`].
    pub fn evaluated_calls(&self) -> impl Iterator<Item = QualifiedName<'_>> {
        self.evaluated_nodes().filter_map(|node| match node {
            NodeRef::FuncCall(call) => QualifiedName::of(&call.funcname),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    /// The names of the functions that `sql` calls when it runs.
    fn evaluated_calls(sql: &str) -> Vec<String> {
        let root = crate::parse(sql).unwrap().into_root().unwrap();
        root.evaluated_calls()
            .map(|name| name.name.to_owned())
            .collect()
    }

    #[test]
    fn stored_expressions_are_not_evaluated() {
        for sql in [
            "create table t (id uuid default gen(), a int check (f(a)), b int generated always as (g(a)) stored)",
            "create domain d as int default f() check (g(value))",
            "create index i on t (f(a)) where g(a)",
            "create view v as select f(a) from t",
            "create rule r as on insert to t do also select f()",
            "create policy p on t using (f(a)) with check (g(a))",
            "alter policy p on t using (f(a))",
            "create trigger tr before insert on t for each row execute function f()",
            "create function h() returns int language sql return f()",
            "alter table t alter column a set default f()",
            "alter table t add constraint c check (f(a)) not valid",
        ] {
            assert_eq!(evaluated_calls(sql), Vec::<String>::new(), "{sql}");
        }
    }

    #[test]
    fn evaluated_expressions() {
        for sql in [
            "select f()",
            "insert into t values (f()) returning a",
            "update t set a = 1 where f(a)",
            "delete from t where f(a)",
            "call f()",
            "create table t2 as select f()",
            "alter table t add column b uuid default f()",
            "alter table t alter column a type text using f(a)",
            "alter table t add constraint c check (f(a))",
        ] {
            assert_eq!(evaluated_calls(sql), ["f"], "{sql}");
        }
        assert_eq!(
            evaluated_calls(
                "alter table t alter column a set default g(), add column b int default f()"
            ),
            ["f"]
        );
    }
}
