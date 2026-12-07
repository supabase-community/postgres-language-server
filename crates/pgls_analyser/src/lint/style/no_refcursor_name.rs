use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{PLpgSqlDatum, PLpgSqlExpr, p_lpg_sql_datum, p_lpg_sql_stmt};

declare_lint_rule! {
    /// A cursor name given as a string in a PL/pgSQL function or `DO` block, like `curs := 'mycursor'`.
    ///
    /// The value of a `refcursor` variable is the name of the cursor that `OPEN` opens. When it
    /// is `NULL`, `OPEN` gives the cursor a unique name; a fixed name fails with
    /// `cursor "..." already in use` while a cursor of that name is open, like when the function
    /// is called twice in a transaction. Pass the `refcursor` variable to the caller instead of
    /// agreeing on a name.
    ///
    /// The rule reports a string or other constant, also cast, that is assigned to a `refcursor`
    /// variable, is its default, or is returned by a function returning `refcursor`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function open_classes() returns refcursor language plpgsql as $$
    /// declare curs refcursor;
    /// begin
    ///   curs := 'classes';
    ///   open curs for select relname from pg_class;
    ///   return curs;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function open_classes() returns refcursor language plpgsql as $$
    /// declare curs refcursor;
    /// begin
    ///   open curs for select relname from pg_class;
    ///   return curs;
    /// end
    /// $$;
    /// ```
    ///
    pub NoRefcursorName {
        version: "next",
        name: "noRefcursorName",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("refcursor-name")],
    }
}

impl LinterRule for NoRefcursorName {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let is_refcursor = |datum: &PLpgSqlDatum| match &datum.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => var.is_refcursor(),
            _ => false,
        };
        // The expressions whose value names a cursor: the defaults of and assignments to
        // `refcursor` variables, and what a function returning `refcursor` returns.
        let defaults = function
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) if var.is_refcursor() => {
                    var.default_val.as_ref()
                }
                _ => None,
            });
        let statements = function
            .statements()
            .filter_map(|stmt| match stmt.node.as_ref()? {
                p_lpg_sql_stmt::Node::StmtAssign(assign) => {
                    let target = function.datums.get(usize::try_from(assign.varno).ok()?)?;
                    if is_refcursor(target) {
                        assign.expr.as_ref()
                    } else {
                        None
                    }
                }
                p_lpg_sql_stmt::Node::StmtReturn(ret) if function.returns_refcursor() => {
                    ret.expr.as_ref()
                }
                _ => None,
            });
        let names: Vec<&PLpgSqlExpr> = defaults.chain(statements).collect();

        let expressions = function.expressions().zip(plpgsql.selects());
        let mut diagnostics = Vec::new();
        for (expr, select) in expressions {
            if !names.iter().any(|name| std::ptr::eq(*name, expr)) {
                continue;
            }
            let constant = select
                .as_ref()
                .and_then(|select| select.single_expression())
                .and_then(|target| target.val.as_deref()?.node.as_ref()?.constant());
            let Some(constant) = constant else {
                continue;
            };
            if constant.isnull {
                continue;
            }
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.expression_range(expr),
                    markup! { "This sets the name of a cursor to a constant." },
                )
                .note(
                    "Leave the refcursor variable NULL, so that OPEN gives the cursor a unique name, and return or pass the variable itself.",
                ),
            );
        }
        diagnostics
    }
}
