use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{
    NodeEnum,
    protobuf::{PLpgSqlStmtOpen, p_lpg_sql_datum, p_lpg_sql_stmt::Node},
};
use pgls_resolve::{Reference, ResolveParams};

declare_lint_rule! {
    /// A `CONSTANT` variable passed to an output parameter of a procedure, or opened as a cursor
    /// without a name.
    ///
    /// `CALL` in PL/pgSQL stores the values of the procedure's `OUT` and `INOUT` parameters in
    /// the variables passed for them. A variable declared `CONSTANT` can't change, so PL/pgSQL
    /// fails when it runs the `CALL`
    /// ([`make_callstmt_target`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2372)).
    /// `OPEN` of a `refcursor` variable that is `NULL` stores the name of the new cursor in it,
    /// so it fails the same way for a `CONSTANT` variable without a value
    /// ([`exec_stmt_open`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4657)).
    /// Postgres rejects the other assignments to a constant, like `:=` and `INTO`, when it
    /// creates the function, but accepts these, so they only show when the statement runs.
    ///
    /// The rule needs the procedure, from the database or created earlier in the file, to know
    /// which of its parameters are output parameters.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create procedure double_it(inout x int) language plpgsql as $$
    /// begin
    ///   x := x * 2;
    /// end
    /// $$;
    ///
    /// create procedure run() language plpgsql as $$
    /// declare
    ///   base constant int := 21;
    /// begin
    ///   call double_it(base);
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create procedure double_it(inout x int) language plpgsql as $$
    /// begin
    ///   x := x * 2;
    /// end
    /// $$;
    ///
    /// create procedure run() language plpgsql as $$
    /// declare
    ///   base constant int := 21;
    ///   result int := base;
    /// begin
    ///   call double_it(result);
    /// end
    /// $$;
    /// ```
    ///
    pub NoConstantAssignment {
        version: "next",
        name: "noConstantAssignment",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("assign-constant")],
    }
}

impl LinterRule for NoConstantAssignment {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let queries = plpgsql.queries();
        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            let call = match &stmt.node {
                Some(Node::StmtOpen(open)) => {
                    diagnostics.extend(Self::open_of_unnamed_constant(plpgsql, index, open));
                    continue;
                }
                Some(Node::StmtCall(call)) => call,
                _ => continue,
            };
            let (Some(expr), Some(root @ NodeEnum::CallStmt(call_stmt))) =
                (&call.expr, queries.get(index).and_then(Option::as_deref))
            else {
                continue;
            };
            let Some(funccall) = &call_stmt.funccall else {
                continue;
            };
            // The names in scope at the `CALL`.
            let Some((_, scope)) = plpgsql
                .expressions()
                .iter()
                .find(|(scoped, _)| std::ptr::eq(*scoped, expr))
            else {
                continue;
            };
            let Some(names) = &scope.plpgsql else {
                continue;
            };
            let resolution = pgls_resolve::resolve(ResolveParams {
                stmt: root,
                catalog: ctx.catalog(),
                search_path: ctx.session().search_path(),
                function: Some(scope),
                transition_tables: plpgsql.transition_tables(ctx.file_context()),
                sql: Some(&expr.query),
                collect_references: true,
                collect_lookups: false,
            });
            let Some((procedure, arguments)) =
                resolution
                    .references
                    .iter()
                    .find_map(|reference| match reference {
                        Reference::Function {
                            location,
                            function,
                            arguments,
                            ..
                        } if *location == funccall.location => Some((function, arguments)),
                        _ => None,
                    })
            else {
                continue;
            };
            let Some(signature) = &procedure.signature else {
                continue;
            };
            for (arg, argument) in funccall.args.iter().zip(arguments) {
                let is_output = signature
                    .arguments
                    .get(argument.parameter)
                    .is_some_and(|parameter| parameter.mode.is_output());
                // A named argument is the value of its `NamedArgExpr`.
                let value = match &arg.node {
                    Some(NodeEnum::NamedArgExpr(named)) => {
                        named.arg.as_deref().and_then(|arg| arg.node.as_ref())
                    }
                    node => node.as_ref(),
                };
                // An unqualified name, which PL/pgSQL passes as the variable it names.
                let Some(NodeEnum::ColumnRef(column)) = value else {
                    continue;
                };
                let [name] = column.fields.as_slice() else {
                    continue;
                };
                let Some(name) = name.string_value().filter(|_| is_output) else {
                    continue;
                };
                let Some(variable) = names.variable_named(name).filter(|variable| {
                    function
                        .datums
                        .get(variable.dno)
                        .is_some_and(|datum| datum.is_constant())
                }) else {
                    continue;
                };
                let name = &variable.name;
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.statement_range(index),
                        markup! { "The CALL assigns to the constant "<Emphasis>{name}</Emphasis>"." },
                    )
                    .detail(
                        None,
                        "It is passed to an output parameter of the procedure, and PL/pgSQL fails when it stores the parameter's value in a CONSTANT variable.",
                    )
                    .note("Pass a variable that isn't CONSTANT."),
                );
            }
        }
        diagnostics
    }
}

impl NoConstantAssignment {
    /// The finding of an `OPEN` of a `CONSTANT` variable without a default, which is `NULL`, so
    /// that `OPEN` stores the name of the new cursor in it.
    fn open_of_unnamed_constant(
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        open: &PLpgSqlStmtOpen,
    ) -> Option<LinterDiagnostic> {
        let datum = usize::try_from(open.curvar)
            .ok()
            .and_then(|dno| plpgsql.function().datums.get(dno))?;
        let Some(p_lpg_sql_datum::Node::Var(var)) = &datum.node else {
            return None;
        };
        if !var.isconst || var.default_val.is_some() {
            return None;
        }
        let name = &var.refname;
        Some(
            LinterDiagnostic::new(
                rule_category!(),
                plpgsql.statement_range(index),
                markup! { "The OPEN assigns to the constant "<Emphasis>{name}</Emphasis>"." },
            )
            .detail(
                None,
                "The variable is NULL, so OPEN stores the name of the new cursor in it, and PL/pgSQL fails because it is CONSTANT.",
            )
            .note("Give the constant the name of the cursor as its value, or drop CONSTANT."),
        )
    }
}
