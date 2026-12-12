use std::collections::HashSet;

use crate::protobuf::{
    PLpgSqlDatum, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlRowField, PLpgSqlStmt, p_lpg_sql_datum,
    p_lpg_sql_stmt::Node,
};

/// The OID of the type `void` ([`pg_type.dat`]).
///
/// [`pg_type.dat`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_type.dat#L577
const VOID_OID: u32 = 2278;

impl PLpgSqlFunction {
    /// Whether the function returns when control reaches the end of its body: PL/pgSQL adds a
    /// `RETURN` there to functions with `OUT` parameters or returning `void` or a set
    /// ([`plpgsql_compile_callback`]), so to procedures and event triggers, and to `DO` blocks
    /// ([`plpgsql_compile_inline`]). Other functions, triggers among them, raise an error there
    /// ([`plpgsql_exec_function`], [`plpgsql_exec_trigger`]).
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L691
    /// [`plpgsql_compile_inline`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L848
    /// [`plpgsql_exec_function`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L636
    /// [`plpgsql_exec_trigger`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1054
    pub fn returns_at_end(&self) -> bool {
        self.out_param_varno >= 0 || self.fn_rettype == VOID_OID || self.fn_retset
    }

    /// The statements of the function's body, depth first in source order, nested ones
    /// included: those of blocks, branches, loops and exception handlers.
    pub fn statements(&self) -> impl Iterator<Item = &PLpgSqlStmt> {
        let mut stack: Vec<&PLpgSqlStmt> = Vec::new();
        if let Some(action) = &self.action {
            let handlers = action.exceptions.iter().flat_map(|block| &block.exc_list);
            stack.extend(handlers.flat_map(|handler| &handler.action).rev());
            stack.extend(action.body.iter().rev());
        }
        std::iter::from_fn(move || {
            let stmt = stack.pop()?;
            let mut children = stmt.children();
            children.reverse();
            stack.extend(children);
            Some(stmt)
        })
    }

    /// The SQL statement that `stmt`, a statement of the function, runs: its
    /// [`PLpgSqlStmt::query`], or the query that the declaration of a bound cursor gives, like the
    /// `SELECT 1` of `c CURSOR FOR SELECT 1`, for an `OPEN` of the cursor and a `FOR` loop over
    /// it ([`exec_stmt_open`], [`exec_stmt_forc`]).
    ///
    /// [`exec_stmt_open`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4777
    /// [`exec_stmt_forc`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2942
    pub fn query_of<'f>(&'f self, stmt: &'f PLpgSqlStmt) -> Option<&'f PLpgSqlExpr> {
        let curvar = match stmt.node.as_ref()? {
            Node::StmtOpen(open) if open.query.is_none() && open.dynquery.is_none() => open.curvar,
            Node::StmtForc(forc) => forc.curvar,
            _ => return stmt.query(),
        };
        self.cursor_query(curvar)
    }

    /// The query whose rows `stmt`, a `FETCH ... INTO`, fetches: that of the declaration of its
    /// bound cursor, which every `OPEN` of the cursor runs. `None` for an unbound cursor and for
    /// a bound one that a statement other than `OPEN` assigns, which may then name a portal that
    /// runs another query ([`exec_stmt_fetch`]).
    ///
    /// Cost: O(statements of the function).
    ///
    /// [`exec_stmt_fetch`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4822
    pub fn fetch_query(&self, stmt: &PLpgSqlStmt) -> Option<&PLpgSqlExpr> {
        let Some(Node::StmtFetch(fetch)) = &stmt.node else {
            return None;
        };
        let query = self.cursor_query(fetch.curvar).filter(|_| !fetch.is_move)?;
        let curvar = usize::try_from(fetch.curvar).ok()?;
        let assigned = self.statements().any(|stmt| {
            !matches!(stmt.node, Some(Node::StmtOpen(_))) && stmt.targets().contains(&curvar)
        });
        (!assigned).then_some(query)
    }

    /// The query that the declaration of the bound cursor `curvar` gives.
    fn cursor_query(&self, curvar: i32) -> Option<&PLpgSqlExpr> {
        match &self.datums.get(usize::try_from(curvar).ok()?)?.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => var.cursor_explicit_expr.as_ref(),
            _ => None,
        }
    }

    /// The variables that are arguments of a cursor, which the cursor's declaration declares, by
    /// their number.
    pub fn cursor_arguments(&self) -> HashSet<i32> {
        self.datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) if var.cursor_explicit_argrow >= 0 => {
                    usize::try_from(var.cursor_explicit_argrow).ok()
                }
                _ => None,
            })
            .filter_map(|argrow| match &self.datums.get(argrow)?.node {
                Some(p_lpg_sql_datum::Node::Row(row)) => Some(row),
                _ => None,
            })
            .flat_map(|row| row.fields.iter().map(|field| field.varno))
            .collect()
    }

    /// The parameters of the cursor that `stmt`, an `OPEN` or a `FOR` over a bound cursor, passes
    /// arguments to, see [`PLpgSqlStmt::cursor_arguments`], in their order. `None` if `stmt`
    /// passes none.
    pub fn cursor_parameters(&self, stmt: &PLpgSqlStmt) -> Option<&[PLpgSqlRowField]> {
        let curvar = match stmt.node.as_ref()? {
            Node::StmtOpen(open) if open.argquery.is_some() => open.curvar,
            Node::StmtForc(forc) if forc.argquery.is_some() => forc.curvar,
            _ => return None,
        };
        let datum = |dno: i32| self.datums.get(usize::try_from(dno).ok()?)?.node.as_ref();
        let Some(p_lpg_sql_datum::Node::Var(cursor)) = datum(curvar) else {
            return None;
        };
        let Some(p_lpg_sql_datum::Node::Row(parameters)) = datum(cursor.cursor_explicit_argrow)
        else {
            return None;
        };
        Some(&parameters.fields)
    }

    /// The expressions of the function: the defaults and cursor queries of its variables, and
    /// those of [`Self::statements`].
    pub fn expressions(&self) -> impl Iterator<Item = &PLpgSqlExpr> {
        self.datums
            .iter()
            .flat_map(PLpgSqlDatum::expressions)
            .chain(self.statements().flat_map(PLpgSqlStmt::expressions))
    }

    /// The variables of the parameters that the caller passes, `IN`, `INOUT` and `VARIADIC` ones,
    /// as indices into [`Self::datums`].
    pub fn input_parameters(&self) -> Vec<usize> {
        self.fn_argvarnos
            .iter()
            .filter_map(|&dno| usize::try_from(dno).ok())
            .collect()
    }

    /// The variables of the parameters that the function returns, `OUT`, `INOUT` and `TABLE`
    /// ones, as indices into [`Self::datums`]. PL/pgSQL returns the row of them, or the variable
    /// of the only one of a function ([`plpgsql_compile_callback`]).
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L370
    pub fn output_parameters(&self) -> Vec<usize> {
        let Some(dno) = usize::try_from(self.out_param_varno).ok() else {
            return Vec::new();
        };
        match self.datums.get(dno) {
            Some(
                datum @ PLpgSqlDatum {
                    node: Some(p_lpg_sql_datum::Node::Row(_)),
                },
            ) => datum.members(),
            Some(_) => vec![dno],
            None => Vec::new(),
        }
    }

    /// The variables that PL/pgSQL sets itself while the function runs, as indices into
    /// [`Self::datums`]: the variable of each integer `FOR` loop, at each iteration from a
    /// counter of its own ([`exec_stmt_fori`]), `FOUND`, after each statement that can find rows,
    /// and the `TG_` variables of a trigger function.
    ///
    /// Cost: O(statements + datums).
    ///
    /// [`exec_stmt_fori`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2696
    pub fn maintained_variables(&self) -> Vec<usize> {
        use crate::protobuf::{PLpgSqlPromiseType, p_lpg_sql_datum::Node as Datum};

        let loops = self.statements().filter_map(|stmt| match &stmt.node {
            Some(Node::StmtFori(stmt)) => Some(stmt.var_dno),
            _ => None,
        });
        let triggers =
            self.datums
                .iter()
                .enumerate()
                .filter_map(|(dno, datum)| match &datum.node {
                    Some(Datum::Var(var))
                        if !matches!(
                            var.promise(),
                            PLpgSqlPromiseType::PlpgsqlPromiseNone
                                | PLpgSqlPromiseType::PlpgsqlPromiseTypeUndefined
                        ) =>
                    {
                        i32::try_from(dno).ok()
                    }
                    _ => None,
                });
        let mut dnos: Vec<usize> = loops
            .chain(std::iter::once(self.found_varno))
            .chain(triggers)
            .filter_map(|dno| usize::try_from(dno).ok())
            .filter(|&dno| dno < self.datums.len())
            .collect();
        dnos.sort_unstable();
        dnos.dedup();
        dnos
    }

    /// The name of the datum `dno` as the body writes it: its name, or for a field of a record
    /// the record's name and the field's, like `r.total`. `None` for a datum without a name.
    pub fn datum_name(&self, dno: usize) -> Option<String> {
        use crate::protobuf::p_lpg_sql_datum::Node as Datum;

        let datum = self.datums.get(dno)?;
        if let Some(Datum::Recfield(field)) = &datum.node {
            let record = usize::try_from(field.recparentno)
                .ok()
                .and_then(|parent| self.datums.get(parent))?
                .name()?;
            return Some(format!("{record}.{}", field.fieldname));
        }
        datum.name().map(str::to_owned)
    }

    /// The variables and records that the body declares, as indices into [`Self::datums`]: those
    /// of its `DECLARE` sections. Not those that PL/pgSQL declares itself, which are on line 0 or
    /// have no name: the parameters, `FOUND`, the variables of triggers, the rows of `INTO a, b`
    /// and of `OUT` parameters, the variable of a `CASE` and the `SQLSTATE` and `SQLERRM` of an
    /// exception handler. Nor the variable of an integer `FOR` loop, the record of a `FOR` loop
    /// over a cursor and the arguments of a cursor, which the loop and `OPEN` declare and assign.
    ///
    /// Cost: O(statements + datums).
    pub fn declared_variables(&self) -> Vec<usize> {
        use crate::protobuf::p_lpg_sql_datum::Node as Datum;

        let mut implicit = vec![false; self.datums.len()];
        let mut mark = |dno: i32| {
            if let Some(implicit) = usize::try_from(dno)
                .ok()
                .and_then(|dno| implicit.get_mut(dno))
            {
                *implicit = true;
            }
        };
        for stmt in self.statements() {
            match &stmt.node {
                Some(Node::StmtFori(stmt)) => mark(stmt.var_dno),
                Some(Node::StmtForc(stmt)) => mark(stmt.var_dno),
                Some(Node::StmtCase(stmt)) => mark(stmt.t_varno),
                Some(Node::StmtBlock(block)) => {
                    if let Some(exceptions) = &block.exceptions {
                        mark(exceptions.sqlstate_varno);
                        mark(exceptions.sqlerrm_varno);
                    }
                }
                _ => {}
            }
        }
        if let Some(exceptions) = self
            .action
            .as_ref()
            .and_then(|action| action.exceptions.as_ref())
        {
            mark(exceptions.sqlstate_varno);
            mark(exceptions.sqlerrm_varno);
        }
        for datum in &self.datums {
            if let Some(Datum::Var(var)) = &datum.node
                && let Some(Some(Datum::Row(arguments))) =
                    usize::try_from(var.cursor_explicit_argrow)
                        .ok()
                        .and_then(|dno| self.datums.get(dno))
                        .map(|datum| &datum.node)
            {
                for argument in &arguments.fields {
                    mark(argument.varno);
                }
            }
        }
        self.datums
            .iter()
            .enumerate()
            .filter(|&(dno, datum)| {
                // Rows are PL/pgSQL's own: a declared composite variable is a record.
                matches!(datum.node, Some(Datum::Var(_) | Datum::Rec(_)))
                    && datum.lineno().is_some_and(|lineno| lineno > 0)
                    && !implicit.get(dno).copied().unwrap_or(true)
            })
            .map(|(dno, _)| dno)
            .collect()
    }

    /// The datums that the target `dno` of an `INTO`, a `FETCH` or a query loop assigns to, in
    /// source order: the fields of a row, which PL/pgSQL makes of a list of variables
    /// ([`read_into_scalar_list`], [`make_scalar_list1`]), and the datum itself otherwise. Empty
    /// for a `dno` that isn't one.
    ///
    /// [`read_into_scalar_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3650
    /// [`make_scalar_list1`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3731
    pub fn target_datums(&self, dno: i32) -> Vec<usize> {
        let Some(datum) = usize::try_from(dno)
            .ok()
            .and_then(|dno| self.datums.get(dno).map(|datum| (dno, datum)))
        else {
            return Vec::new();
        };
        match &datum.1.node {
            Some(p_lpg_sql_datum::Node::Row(row)) => row
                .fields
                .iter()
                .filter_map(|field| usize::try_from(field.varno).ok())
                .collect(),
            _ => vec![datum.0],
        }
    }
}

#[cfg(feature = "testing")]
impl PLpgSqlFunction {
    /// Why the tree doesn't fit `body`, the body it was compiled from, if it doesn't: a line
    /// that isn't one of the body, an empty expression, or a dynamic query that isn't one of its
    /// statement's expressions. The oracle of the regression, corpus and fuzz tests.
    pub fn tree_problem(&self, body: &str) -> Option<String> {
        let Some(action) = &self.action else {
            return Some("no body".to_owned());
        };
        // Lines are counted from the line of the opening `$$`. PL/pgSQL's own statements and
        // variables, like the `RETURN` it adds at the end and `found`, are on line 0, and the row
        // of the `OUT` parameters on line -1 ([`build_row_from_vars`]).
        //
        // [`build_row_from_vars`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1846
        let lines = body.split('\n').count();
        if let Some(lineno) = self
            .linenos(action.lineno)
            .find(|&lineno| lineno < -1 || usize::try_from(lineno).is_ok_and(|x| x > lines))
        {
            return Some(format!("line {lineno} of a body of {lines} lines"));
        }
        if let Some(expr) = self
            .expressions()
            .find(|expr| expr.query.trim_matches(crate::Whitespace::CHARS).is_empty())
        {
            return Some(format!("an empty expression: {expr:?}"));
        }
        for statement in self.statements() {
            let Some(dynamic) = statement.dynamic_query() else {
                continue;
            };
            if !statement
                .expressions()
                .into_iter()
                .any(|expr| std::ptr::eq(expr, dynamic))
            {
                return Some(format!(
                    "the dynamic query `{}` on line {} isn't an expression of its statement",
                    dynamic.query,
                    statement.lineno()
                ));
            }
        }
        None
    }

    /// The lines of the function's block, given as `block`, its statements, their branches and
    /// exception handlers, and its variables.
    fn linenos(&self, block: i32) -> impl Iterator<Item = i32> {
        use crate::protobuf::p_lpg_sql_stmt::Node;

        let statements = self.statements().flat_map(|statement| {
            let mut linenos = vec![statement.lineno()];
            match &statement.node {
                Some(Node::StmtBlock(block)) => linenos.extend(
                    block
                        .exceptions
                        .iter()
                        .flat_map(|exceptions| &exceptions.exc_list)
                        .map(|handler| handler.lineno),
                ),
                Some(Node::StmtIf(stmt)) => {
                    linenos.extend(stmt.elsif_list.iter().map(|elsif| elsif.lineno))
                }
                Some(Node::StmtCase(stmt)) => {
                    linenos.extend(stmt.case_when_list.iter().map(|when| when.lineno))
                }
                _ => {}
            }
            linenos
        });
        let handlers = self
            .action
            .iter()
            .flat_map(|action| &action.exceptions)
            .flat_map(|exceptions| &exceptions.exc_list)
            .map(|handler| handler.lineno);
        let datums = self.datums.iter().filter_map(PLpgSqlDatum::lineno);
        std::iter::once(block)
            .chain(handlers)
            .chain(statements)
            .chain(datums)
    }
}

#[cfg(test)]
mod tests {
    use crate::parse_plpgsql;

    #[cfg(feature = "testing")]
    #[test]
    fn tree_fits_its_body() {
        let sql = "create function f(a int, out b int) language plpgsql as $$
            declare x int := a;
            begin
              if x > 0 then b := x; elsif x < 0 then b := -x; end if;
              execute 'select 1';
            exception when others then b := null;
            end $$";
        let result = parse_plpgsql(sql).unwrap();
        let function = result.function().unwrap();
        let body = sql.split("$$").nth(1).unwrap();
        assert_eq!(function.tree_problem(body), None);
        assert_eq!(
            function.tree_problem("begin end"),
            Some("line 3 of a body of 1 lines".to_owned())
        );
    }

    /// `\u{85}` is whitespace to Rust but an identifier character to Postgres, so the
    /// expression `\u{85}` isn't empty. From the `plpgsql_parse` fuzz target.
    #[cfg(feature = "testing")]
    #[test]
    fn non_ascii_whitespace_is_not_an_empty_expression() {
        let body = " <<b>> begin\n  raise notice 'b.c = %, b.d = %', b.c, \u{85};\nend";
        let result = parse_plpgsql(&format!("do $${body}$$")).unwrap();
        let function = result.function().unwrap();
        assert_eq!(function.tree_problem(body), None);
    }

    /// An `OPEN` of a bound cursor and a `FOR` loop over one run the query of its declaration.
    #[test]
    fn query_of_bound_cursors() {
        let result = parse_plpgsql(
            "create function f() returns void language plpgsql as $$
            declare r record; c refcursor; b cursor for select 1; d cursor (n int) for select n;
            begin
              open b;
              for r in d(2) loop null; end loop;
              open c for select 3;
              open c for execute 'select 4';
              close b;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let queries: Vec<_> = function
            .statements()
            .map(|stmt| function.query_of(stmt).map(|query| query.query.as_str()))
            .collect();
        assert_eq!(
            queries,
            [
                Some("select 1"),
                Some("select n"),
                Some("select 3"),
                None,
                None,
                None
            ]
        );
    }

    /// A `FETCH ... INTO` of a bound cursor fetches the rows of its query, unless a statement
    /// other than `OPEN` assigns the cursor.
    #[test]
    fn fetch_query_of_bound_cursors() {
        let result = parse_plpgsql(
            "create function f(o refcursor) returns void language plpgsql as $$
            declare a int; b cursor for select 1; c cursor for select 2; u refcursor;
            begin
              open b;
              fetch b into a;
              move b;
              c := o;
              fetch c into a;
              open u for select 3;
              fetch u into a;
            end $$",
        )
        .unwrap();
        let function = result.function().unwrap();
        let queries: Vec<_> = function
            .statements()
            .map(|stmt| function.fetch_query(stmt).map(|query| query.query.as_str()))
            .collect();
        assert_eq!(
            queries,
            // The last is the `RETURN` that PL/pgSQL adds.
            [None, Some("select 1"), None, None, None, None, None, None]
        );
    }

    /// The functions that return at the end of their body are those to which PL/pgSQL added a
    /// `RETURN` on line 0.
    #[test]
    fn returns_at_end_where_plpgsql_adds_a_return() {
        use crate::protobuf::p_lpg_sql_stmt::Node;

        for (sql, returns_at_end) in [
            ("create function f() returns int", false),
            ("create function f() returns mytype", false),
            ("create function f() returns trigger", false),
            ("create function f() returns void", true),
            ("create function f() returns pg_catalog.void", true),
            ("create function f() returns setof int", true),
            ("create function f() returns table(a int)", true),
            ("create function f(out a int)", true),
            ("create function f(out a int, out b int)", true),
            ("create function f(inout a int) returns int", true),
            ("create procedure p()", true),
            ("create procedure p(inout a int)", true),
            ("create function f() returns event_trigger", true),
        ] {
            let function = parse_plpgsql(&format!("{sql} language plpgsql as $$begin null; end$$"))
                .unwrap()
                .into_functions()
                .remove(0);
            assert_eq!(function.returns_at_end(), returns_at_end, "{sql}");
            let added_return = function
                .statements()
                .any(|stmt| stmt.lineno() == 0 && matches!(stmt.node, Some(Node::StmtReturn(_))));
            assert_eq!(added_return, returns_at_end, "{sql}");
        }
        let function = parse_plpgsql("do $$begin null; end$$")
            .unwrap()
            .into_functions()
            .remove(0);
        assert!(function.returns_at_end());
    }
}
