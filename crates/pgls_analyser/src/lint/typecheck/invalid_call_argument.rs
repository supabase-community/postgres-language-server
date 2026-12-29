use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::{Type, format_type};
use pgls_catalog::{FunctionKind, TypeKind};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_query::protobuf::p_lpg_sql_stmt::Node as Stmt;
use pgls_resolve::{Reference, ResolveParams};

declare_lint_rule! {
    /// A `CALL` in a PL/pgSQL function or `DO` block passes something other than a variable to an output parameter of the procedure.
    ///
    /// PL/pgSQL stores the values of the `OUT` and `INOUT` parameters of a procedure in the
    /// variables passed for them. An argument that isn't a variable, like a constant or an
    /// expression, fails with `42601 syntax_error` when the `CALL` runs
    /// ([`make_callstmt_target`]). So does a variable or a parameter of the function of another
    /// type than the parameter, which Postgres converts to the parameter's type, so that it is an
    /// expression too ([`transformCallStmt`]).
    ///
    /// [`make_callstmt_target`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2289
    /// [`transformCallStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L3253
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create procedure typecheck_next_id(inout id int) language plpgsql as $$
    /// begin
    ///   id := id + 1;
    /// end
    /// $$;
    /// do $$
    /// begin
    ///   call typecheck_next_id(1);
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create procedure typecheck_next_id(inout id int) language plpgsql as $$
    /// begin
    ///   id := id + 1;
    /// end
    /// $$;
    /// do $$
    /// declare
    ///   id int := 1;
    /// begin
    ///   call typecheck_next_id(id);
    /// end
    /// $$;
    /// ```
    ///
    pub InvalidCallArgument {
        version: "next",
        name: "invalidCallArgument",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("call-out-not-writable")],
    }
}

impl LinterRule for InvalidCallArgument {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let file_context = ctx.file_context();
        let catalog = ctx.catalog();
        let types = plpgsql.datum_types(file_context);
        let mut diagnostics = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            let Some(Stmt::StmtCall(call)) = &stmt.node else {
                continue;
            };
            let Some(expr) = call.expr.as_ref().filter(|_| call.is_call) else {
                continue;
            };
            let (Some(value), Some(scope)) =
                (plpgsql.resolved(expr, file_context), plpgsql.scope(expr))
            else {
                continue;
            };
            let NodeEnum::CallStmt(call_stmt) = value.statement.as_ref() else {
                continue;
            };
            let Some(funccall) = &call_stmt.funccall else {
                continue;
            };
            // The procedure, with the parameter each argument is passed to.
            let resolution = pgls_resolve::resolve(ResolveParams {
                stmt: &value.statement,
                catalog,
                search_path: ctx.session().search_path(),
                function: Some(scope),
                transition_tables: plpgsql.transition_tables(file_context),
                sql: None,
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
            let Some(signature) = procedure
                .signature
                .as_ref()
                .filter(|_| procedure.kind == FunctionKind::Procedure)
            else {
                continue;
            };
            for (position, (arg, argument)) in funccall.args.iter().zip(arguments).enumerate() {
                let Some(parameter) = signature
                    .arguments
                    .get(argument.parameter)
                    .filter(|parameter| parameter.mode.is_output())
                else {
                    continue;
                };
                let name = parameter
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("${}", argument.parameter + 1));
                // A named argument is the value of its `NamedArgExpr`.
                let value = match &arg.node {
                    Some(NodeEnum::NamedArgExpr(named)) => {
                        named.arg.as_deref().and_then(|arg| arg.node.as_ref())
                    }
                    node => node.as_ref(),
                };
                // A variable, or a parameter of the function by name or as `$n`, which PL/pgSQL
                // passes as the variable it is.
                let (dno, written) = match value {
                    Some(NodeEnum::ColumnRef(column)) => {
                        let [field] = column.fields.as_slice() else {
                            continue;
                        };
                        let Some(name) = field.string_value() else {
                            continue;
                        };
                        let Some(dno) = scope.plpgsql_datum_named(name) else {
                            continue;
                        };
                        (dno, name.to_owned())
                    }
                    // The parameters are the first datums.
                    Some(NodeEnum::ParamRef(param)) => {
                        let Some(dno) = usize::try_from(param.number - 1)
                            .ok()
                            .filter(|&dno| dno < scope.params.len())
                        else {
                            continue;
                        };
                        (dno, format!("${}", param.number))
                    }
                    None => continue,
                    Some(_) => {
                        let position = position + 1;
                        diagnostics.push(
                            LinterDiagnostic::new(
                                rule_category!(),
                                plpgsql.statement_range(index),
                                markup! {
                                    "Argument "{position}" of the CALL is passed to the output parameter "<Emphasis>{name}</Emphasis>", but it isn't a variable."
                                },
                            )
                            .detail(None, "PL/pgSQL stores the values of output parameters in the variables passed for them. It fails when the CALL runs.")
                            .note("Pass a variable."),
                        );
                        continue;
                    }
                };
                let (Some(Some(Type::Named(found))), Some(expected)) =
                    (types.get(dno), &parameter.ty)
                else {
                    continue;
                };
                // A polymorphic parameter takes the type of its argument.
                let pseudo = catalog
                    .type_by_id(expected)
                    .found()
                    .is_none_or(|info| info.kind.is_none_or(|kind| kind == TypeKind::Pseudo));
                if found == expected || pseudo {
                    continue;
                }
                let (Some(found), Some(expected)) = (
                    format_type(catalog, &Type::Named(found.clone())),
                    format_type(catalog, &Type::Named(expected.clone())),
                ) else {
                    continue;
                };
                let kind = if dno < scope.params.len() {
                    "parameter"
                } else {
                    "variable"
                };
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.statement_range(index),
                        markup! {
                            "The "{kind}" "<Emphasis>{written}</Emphasis>" of type "{found}" is passed to the output parameter "<Emphasis>{name}</Emphasis>" of type "{expected}"."
                        },
                    )
                    .detail(None, "Postgres converts the argument to the parameter's type, and PL/pgSQL can't store the parameter's value in a converted argument. It fails when the CALL runs.")
                    .note("Pass a variable of the parameter's type."),
                );
            }
        }
        diagnostics
    }
}
