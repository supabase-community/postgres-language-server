use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_query::protobuf::{FunctionParameterMode, p_lpg_sql_datum};
use pgls_resolve::{Reference, ResolveParams};

declare_lint_rule! {
    /// A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it.
    ///
    /// `EXECUTE`, `FOR ... IN EXECUTE`, `OPEN ... FOR EXECUTE` and `RETURN QUERY EXECUTE` run the
    /// string they get as SQL. A parameter of type `text`, `varchar`, `char(n)` or `name` that is
    /// concatenated into it with `||` becomes SQL too: a caller who passes
    /// `users; drop table users` runs their own statement, in a `SECURITY DEFINER` function
    /// with the privileges of its owner. Quote the value with `quote_ident` for a name and
    /// `quote_literal` or `quote_nullable` for a value, use `format` with `%I` or `%L`, or better,
    /// pass a value with `USING`.
    ///
    /// The rule reports a parameter that is an operand of the `||` operators that build the
    /// query, an argument that `format` inserts with `%s`, or the whole query, and that the
    /// function never assigns, so that its value is the caller's. It doesn't follow values
    /// through variables or through function calls like `upper(p)`, `coalesce`, `CASE` and casts.
    /// The `USING` values aren't SQL and are never reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function app.count_rows(tab text) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from ' || tab into n;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function app.count_rows(tab text) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from ' || quote_ident(tab) into n;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnsafeDynamicSql {
        version: "next",
        name: "noUnsafeDynamicSql",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("sql-injection")],
    }
}

impl LinterRule for NoUnsafeDynamicSql {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        // Only the parameters of a function have a value from outside, see `is_callers_string`.
        let NodeEnum::CreateFunctionStmt(create_fn) = ctx.stmt() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        // A parameter that the body assigns may hold a quoted value. Its variable is the datum
        // of its index: PL/pgSQL declares the parameters first, in order ([`plpgsql_compile_callback`]).
        //
        // [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
        let is_callers_string = |index: usize| {
            let Some(NodeEnum::FunctionParameter(parameter)) = create_fn
                .parameters
                .get(index)
                .and_then(|parameter| parameter.node.as_ref())
            else {
                return false;
            };
            let is_input = !matches!(
                parameter.mode(),
                FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable
            );
            let is_string = matches!(
                function.datums.get(index).and_then(|datum| datum.node.as_ref()),
                Some(p_lpg_sql_datum::Node::Var(var))
                    if var.datatype.as_ref().is_some_and(|datatype| datatype.is_string())
            );
            is_input && is_string && !plpgsql.usage().may_be_assigned(index)
        };

        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            let Some(query) = stmt.dynamic_query() else {
                continue;
            };
            let Some(value) = query.value() else {
                continue;
            };
            let Some((_, context)) = plpgsql
                .expressions()
                .iter()
                .find(|(expr, _)| std::ptr::eq(*expr, query))
            else {
                continue;
            };
            let statement_range = plpgsql
                .locations()
                .and_then(|locations| locations.statements.get(index)?.range);
            let embedded = plpgsql.locations().and_then(|locations| {
                let location = locations.statements.get(index)?;
                let expression = location
                    .expressions
                    .iter()
                    .find(|expression| std::ptr::eq(expression.expr, query))?;
                Some(expression.statement.clone()?.into_select(value))
            });
            let sql = embedded.as_ref().map_or_else(
                || format!("SELECT {value}"),
                |embedded| embedded.sql.clone(),
            );
            let Ok(Some(root)) = pgls_query::parse(&sql).map(|parsed| parsed.into_root()) else {
                continue;
            };
            let NodeEnum::SelectStmt(select) = &root else {
                continue;
            };
            let Some(NodeEnum::ResTarget(target)) = select
                .target_list
                .first()
                .and_then(|target| target.node.as_ref())
            else {
                continue;
            };
            let Some(query_value) = target.val.as_deref() else {
                continue;
            };
            let operands: Vec<i32> = query_value
                .concatenation_operands()
                .into_iter()
                .filter_map(|operand| match operand.node.as_ref()? {
                    NodeEnum::ColumnRef(column) => Some(column.location),
                    NodeEnum::ParamRef(parameter) => Some(parameter.location),
                    _ => None,
                })
                .collect();
            if operands.is_empty() {
                continue;
            }

            let resolution = pgls_resolve::resolve(ResolveParams {
                stmt: &root,
                catalog: ctx.catalog(),
                search_path: ctx.session().search_path(),
                function: Some(context),
                transition_tables: plpgsql.transition_tables(ctx.file_context()),
                sql: Some(&sql),
                collect_references: true,
                collect_lookups: false,
            });
            for reference in &resolution.references {
                let Reference::Parameter {
                    location,
                    span,
                    index: parameter,
                } = reference
                else {
                    continue;
                };
                if !operands.contains(location) || !is_callers_string(*parameter) {
                    continue;
                }
                let name = context
                    .params
                    .get(*parameter)
                    .and_then(|parameter| parameter.name.clone())
                    .unwrap_or_else(|| format!("${}", parameter + 1));
                let span = embedded
                    .as_ref()
                    .zip(*span)
                    .map(|(embedded, span)| embedded.source_range(span))
                    .or(statement_range)
                    .or_else(|| plpgsql.body_range());
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! {
                            "Parameter "<Emphasis>{name}</Emphasis>" is concatenated into dynamic SQL without quoting."
                        },
                    )
                    .detail(
                        statement_range,
                        "This statement runs the string as SQL, so a caller can pass SQL in the parameter.",
                    )
                    .note(markup! {
                        "Quote it with "<Emphasis>"quote_ident"</Emphasis>" for a name or "<Emphasis>"quote_literal"</Emphasis>" for a value, or pass a value with "<Emphasis>"USING"</Emphasis>"."
                    }),
                );
            }
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("security", "noUnsafeDynamicSql", sql)
    }

    #[test]
    fn points_at_the_parameter() {
        assert_eq!(
            spans(
                "create function f(tab text, n int) returns void language plpgsql as $$
                begin
                  execute 'delete from ' || tab || ' where id = ' || n;
                  execute 'delete from ' || $1;
                end $$"
            ),
            ["tab", "$1"]
        );
    }

    /// The spans are in the source, also where the body escapes quotes.
    #[test]
    fn points_into_an_escaped_body() {
        assert_eq!(
            spans(
                "select 1; create function f(tab text) returns void language plpgsql as 'begin execute ''truncate '' || tab; end'"
            ),
            ["tab"]
        );
    }
}
