use crate::{
    NodeEnum,
    protobuf::{
        CreateFunctionStmt, DefElem, FunctionParameterMode, Node, TypeName, VariableSetKind,
        VariableSetStmt,
    },
};

impl CreateFunctionStmt {
    /// The string value of an option, like `language`, or `as` with the body.
    ///
    /// The argument is a string or, for `as`, a list of strings. A list of two strings is the
    /// object file and the link symbol of a C function ([`interpret_AS_clause`]), so only a list
    /// of one string has a value.
    ///
    /// [`interpret_AS_clause`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L866
    pub fn option_value(&self, name: &str) -> Option<&str> {
        let option = DefElem::find(&self.options, name)?;
        match option.arg.as_deref()?.node.as_ref()? {
            NodeEnum::String(value) => Some(value.sval.as_str()),
            NodeEnum::List(list) => match list.items.as_slice() {
                [item] => item.string_value(),
                _ => None,
            },
            _ => None,
        }
    }

    /// The string body, the value of the `as` option. `None` for a function with a `BEGIN ATOMIC`
    /// or `RETURN` body, also if it has an `AS` string too, which Postgres rejects
    /// ([`interpret_AS_clause`]).
    ///
    /// [`interpret_AS_clause`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L881
    pub fn string_body(&self) -> Option<&str> {
        if self.sql_body.is_some() {
            return None;
        }
        self.option_value("as")
    }

    /// [`Self::option_value`], to change the value. Like [`DefElem::find`], it reads the last
    /// option with the name; Postgres rejects a repeated option of `CREATE FUNCTION`.
    pub fn option_value_mut(&mut self, name: &str) -> Option<&mut String> {
        let option = DefElem::find_mut(&mut self.options, name)?;
        match option.arg.as_deref_mut()?.node.as_mut()? {
            NodeEnum::String(value) => Some(&mut value.sval),
            NodeEnum::List(list) => match list.items.as_mut_slice() {
                [item] => match item.node.as_mut()? {
                    NodeEnum::String(value) => Some(&mut value.sval),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }

    /// The `SET search_path` clause that the function runs with, and its option, which has the
    /// location of `SET`. The `SET` and `RESET` clauses apply in order, like in
    /// [`update_proconfig_value`]: `RESET search_path`, `SET search_path TO DEFAULT` and
    /// `RESET ALL` remove the setting. After the clauses of the function come those of `later`,
    /// the actions of the `ALTER FUNCTION` statements after it. `None` if the function runs with
    /// the search path of the session that calls it.
    ///
    /// [`update_proconfig_value`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L660
    pub fn search_path_setting<'a>(
        &'a self,
        later: &[&'a [Node]],
    ) -> Option<(&'a DefElem, &'a VariableSetStmt)> {
        let mut setting = None;
        for option in self.options.iter().chain(later.iter().copied().flatten()) {
            let Some(NodeEnum::DefElem(def)) = option.node.as_ref() else {
                continue;
            };
            let Some(NodeEnum::VariableSetStmt(stmt)) = def
                .arg
                .as_deref()
                .and_then(|arg| arg.node.as_ref())
                .filter(|_| def.defname == "set")
            else {
                continue;
            };
            match stmt.kind() {
                VariableSetKind::VarResetAll => setting = None,
                _ if !stmt.name.eq_ignore_ascii_case("search_path") => {}
                VariableSetKind::VarSetValue if !stmt.args.is_empty() => {
                    setting = Some((def.as_ref(), stmt.as_ref()));
                }
                VariableSetKind::VarSetCurrent => setting = Some((def.as_ref(), stmt.as_ref())),
                _ => setting = None,
            }
        }
        setting
    }

    /// The types of the input parameters, which identify the function with its name: those that
    /// aren't `OUT` or `TABLE` ([`interpret_function_parameter_list`]).
    ///
    /// [`interpret_function_parameter_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L183
    pub fn input_types(&self) -> impl Iterator<Item = &TypeName> + Clone {
        self.parameters
            .iter()
            .filter_map(|parameter| match parameter.node.as_ref()? {
                NodeEnum::FunctionParameter(parameter)
                    if !matches!(
                        parameter.mode(),
                        FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable
                    ) =>
                {
                    parameter.arg_type.as_ref()
                }
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeEnum, protobuf::CreateFunctionStmt};

    fn create_function(sql: &str) -> CreateFunctionStmt {
        match crate::parse(sql).unwrap().into_root().unwrap() {
            NodeEnum::CreateFunctionStmt(stmt) => *stmt,
            _ => panic!("Expected CreateFunctionStmt"),
        }
    }

    #[test]
    fn option_values() {
        let create_fn = create_function(
            "
            CREATE OR REPLACE FUNCTION public.f1()
            RETURNS boolean
            LANGUAGE plpgsql
            AS $function$
            declare r t1 := (select t1 from t1 where a = 1);
            BEGIN
              if r.c is null or
                 true is false
                then -- there is bug - table t1 missing \"c\" column
                RAISE NOTICE 'c is null';
              end if;
            END;
            $function$;
"
            .trim(),
        );

        assert_eq!(create_fn.option_value("language"), Some("plpgsql"));
        assert!(create_fn.option_value("as").is_some());
    }

    #[test]
    fn the_object_file_of_a_c_function_is_not_its_body() {
        let create_fn =
            create_function("create function f() returns int language c as 'my_lib', 'my_symbol'");

        assert_eq!(create_fn.option_value("language"), Some("c"));
        assert_eq!(create_fn.option_value("as"), None);
    }

    #[test]
    fn changed_option_values() {
        let mut create_fn =
            create_function("create function f() returns int language sql as 'select 1'");

        *create_fn.option_value_mut("as").unwrap() = "select 2".to_owned();
        assert_eq!(create_fn.option_value("as"), Some("select 2"));
        assert_eq!(create_fn.option_value_mut("volatility"), None);
    }

    fn search_path(sql: &str) -> Option<Option<Vec<String>>> {
        let create_fn = create_function(sql);
        let (_, stmt) = create_fn.search_path_setting(&[])?;
        Some(stmt.string_values().map(|values| {
            values
                .into_iter()
                .map(|(value, _)| value.to_owned())
                .collect()
        }))
    }

    #[test]
    fn search_path_settings() {
        let f = "create function f() returns int language sql as 'select 1'";
        assert_eq!(search_path(f), None);
        assert_eq!(
            search_path(&format!("{f} set search_path = app, \"My App\", 'pg_temp'")),
            Some(Some(vec!["app".into(), "My App".into(), "pg_temp".into()]))
        );
        assert_eq!(
            search_path(&format!("{f} set search_path = ''")),
            Some(Some(vec![String::new()]))
        );
        assert_eq!(
            search_path(&format!("{f} set search_path from current")),
            Some(None)
        );
        // The last clause wins, and the other settings don't count.
        assert_eq!(
            search_path(&format!(
                "{f} set search_path = a set work_mem = '1MB' set search_path = b"
            )),
            Some(Some(vec!["b".into()]))
        );
        assert_eq!(
            search_path(&format!("{f} set search_path = a reset search_path")),
            None
        );
        assert_eq!(
            search_path(&format!(
                "{f} set search_path = a set search_path to default"
            )),
            None
        );
        assert_eq!(
            search_path(&format!("{f} set search_path = a reset all")),
            None
        );
        assert_eq!(
            search_path(&format!("{f} reset all set search_path = a")),
            Some(Some(vec!["a".into()]))
        );
    }
}
