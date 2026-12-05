use crate::{CollectReferences, LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::Behavior;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, NodeRef};
use pgls_resolve::Reference;

declare_lint_rule! {
    /// A query in an `IMMUTABLE` or `STABLE` function that is more volatile than the function.
    ///
    /// An `IMMUTABLE` function promises the same result for the same arguments, forever: it may
    /// not read tables or call `STABLE` or `VOLATILE` functions and operators. A `STABLE`
    /// function promises the same result within one statement: it may not call `VOLATILE`
    /// functions, like `random()` or `nextval()`. Postgres doesn't check the promise, it relies on
    /// it ([Function Volatility Categories](https://www.postgresql.org/docs/current/xfunc-volatility.html)):
    ///
    /// - the planner computes a call of an `IMMUTABLE` function with constant arguments once,
    ///   while planning ([`evaluate_function`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/optimizer/util/clauses.c#L4636)),
    ///   so a prepared statement or a cached plan keeps an outdated result,
    /// - an index on an expression or a partition key accepts `IMMUTABLE` functions only, and
    ///   gives wrong results when they don't keep their promise, like after a change of the time
    ///   zone or of a table that the function reads,
    /// - a `STABLE` function can be called once for an index scan instead of once per row, so a
    ///   volatile call in it runs less often than written.
    ///
    /// The rule checks the statements of `SQL` functions and the queries and expressions of
    /// PL/pgSQL functions, once per statement, against the volatility of the functions and
    /// operators they call and the tables they read, as the database has them. A data-modifying
    /// statement isn't reported, see `noWriteInStableFunction`, and nor are casts, `CURRENT_DATE`
    /// and the like, which the rule doesn't model, or calls whose function isn't certain.
    ///
    /// Postgres accepts the function, and calls it as declared.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table settings (name text, value text);
    /// create function setting(setting_name text) returns text immutable language sql
    ///   as $$ select value from settings where name = setting_name $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table settings (name text, value text);
    /// create function setting(setting_name text) returns text stable language sql
    ///   as $$ select value from settings where name = setting_name $$;
    /// ```
    ///
    pub VolatilityMismatch {
        version: "next",
        name: "volatilityMismatch",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("volatility-too-low")],
    }
}

impl LinterRule for VolatilityMismatch {
    type Options = ();

    const READS_REFERENCES: CollectReferences = CollectReferences::InBodies;

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(function) = ctx.function() else {
            return Vec::new();
        };
        let declared = match function.volatility {
            Some(declared @ (Behavior::Immutable | Behavior::Stable)) => declared,
            _ => return Vec::new(),
        };
        if !Self::is_read_only_query(ctx.stmt()) {
            return Vec::new();
        }
        // The most volatile reference that the function's volatility doesn't allow, the first
        // of them.
        let mut found: Option<(&Reference, Behavior)> = None;
        for reference in ctx.references() {
            let volatility = match reference {
                Reference::Function { function, .. } => function.volatility,
                Reference::Operator { operator, .. } => operator.volatility,
                // Reading a table gives the same result within a statement only.
                Reference::Relation { .. } => Some(Behavior::Stable),
                _ => None,
            };
            let Some(volatility) = volatility else {
                continue;
            };
            if Self::rank(volatility) > Self::rank(declared)
                && found.is_none_or(|(_, worst)| Self::rank(volatility) > Self::rank(worst))
            {
                found = Some((reference, volatility));
            }
        }
        let Some((reference, volatility)) = found else {
            return Vec::new();
        };
        let declared = declared.keyword();
        let volatility = volatility.keyword();
        let function_name = function.function_name.as_str();
        let message = match reference {
            Reference::Function { function, .. } => {
                let name = function.name.as_str();
                markup! {
                    <Emphasis>{function_name}</Emphasis>" is declared "{declared}", but calls "<Emphasis>{name}</Emphasis>", which is "{volatility}"."
                }
                .to_owned()
            }
            Reference::Operator { operator, .. } => {
                let name = operator.name.as_str();
                markup! {
                    <Emphasis>{function_name}</Emphasis>" is declared "{declared}", but its operator "<Emphasis>{name}</Emphasis>" is "{volatility}"."
                }
                .to_owned()
            }
            _ => markup! {
                <Emphasis>{function_name}</Emphasis>" is declared "{declared}", but reads a table, which is "{volatility}"."
            }
            .to_owned(),
        };
        let detail = if declared == "IMMUTABLE" {
            "Postgres may compute a call of an IMMUTABLE function once, while planning, and index expressions keep its results, so they can be outdated."
        } else {
            "Postgres may call a STABLE function once for many rows, so the VOLATILE call runs less often than written."
        };
        vec![
            LinterDiagnostic::new(rule_category!(), reference.span(), message)
                .detail(None, detail)
                .note(markup! {
                    "Declare the function "{volatility}", and check the functions that call it too."
                }),
        ]
    }
}

impl VolatilityMismatch {
    /// The order of volatilities, from `IMMUTABLE` to `VOLATILE`.
    fn rank(volatility: Behavior) -> u8 {
        match volatility {
            Behavior::Immutable => 0,
            Behavior::Stable => 1,
            Behavior::Volatile => 2,
        }
    }

    /// Whether `stmt` is a query that only reads: a `SELECT` without a data-modifying `WITH`,
    /// `FOR UPDATE` or `INTO`. The others need a `VOLATILE` function anyway, and PL/pgSQL fails
    /// when it runs them in a `STABLE` or `IMMUTABLE` one.
    fn is_read_only_query(stmt: &NodeEnum) -> bool {
        let NodeEnum::SelectStmt(select) = stmt else {
            return false;
        };
        let writes = |select: &pgls_query::protobuf::SelectStmt| {
            !select.locking_clause.is_empty() || select.into_clause.is_some()
        };
        !writes(select)
            && !stmt.iter().any(|node| match node {
                NodeRef::SelectStmt(select) => writes(select),
                NodeRef::InsertStmt(_)
                | NodeRef::UpdateStmt(_)
                | NodeRef::DeleteStmt(_)
                | NodeRef::MergeStmt(_) => true,
                _ => false,
            })
    }
}
