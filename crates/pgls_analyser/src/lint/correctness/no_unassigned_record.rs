use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// A `record` variable of a PL/pgSQL function or `DO` block whose fields are used, but that is never assigned.
    ///
    /// A variable declared `record` has no fields until a row is assigned to it, by `:=`,
    /// `INTO`, `FETCH`, a `FOR` loop or a `CALL`. A record named in a `CALL` may be passed to an
    /// output parameter, and isn't reported. Reading or assigning one of its fields before
    /// fails with `55000 object_not_in_prerequisite_state`, `record "r" is not assigned yet`
    /// ([`instantiate_empty_record_variable`]). The rule reports records that nothing assigns,
    /// so that every use of their fields fails, at their declaration. A variable of a composite
    /// type isn't reported: its fields are `NULL` until it is assigned.
    ///
    /// [`instantiate_empty_record_variable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7810
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function last_name() returns text language plpgsql as $$
    /// declare
    ///   r record;
    /// begin
    ///   return r.name;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function last_name() returns text language plpgsql as $$
    /// declare
    ///   r record;
    /// begin
    ///   select 'x' as name into r;
    ///   return r.name;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnassignedRecord {
        version: "next",
        name: "noUnassignedRecord",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("record-not-assigned")],
    }
}

impl LinterRule for NoUnassignedRecord {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let datums = &plpgsql.function().datums;
        // The datums that a statement assigns: its targets, and the variables of a target row.
        let mut assigned = vec![false; datums.len()];
        // libpg_query doesn't know which arguments of a `CALL` are output parameters, so any
        // record named in a `CALL` may be assigned.
        let calls: Vec<String> = plpgsql
            .function()
            .statements()
            .filter_map(|stmt| match &stmt.node {
                Some(Stmt::StmtCall(call)) => Some(call.expr.as_ref()?.query.to_lowercase()),
                _ => None,
            })
            .collect();
        for stmt in plpgsql.function().statements() {
            for dno in stmt.targets() {
                let Some(datum) = datums.get(dno) else {
                    continue;
                };
                let members = match datum.node {
                    Some(Datum::Row(_)) => datum.members(),
                    _ => Vec::new(),
                };
                for dno in std::iter::once(dno).chain(members) {
                    if let Some(assigned) = assigned.get_mut(dno) {
                        *assigned = true;
                    }
                }
            }
        }
        // The records whose fields are read or assigned, like `r` of `r.f`.
        let mut fields_used = vec![false; datums.len()];
        for datum in datums {
            if let Some(Datum::Recfield(field)) = &datum.node
                && let Some(used) = usize::try_from(field.recparentno)
                    .ok()
                    .and_then(|dno| fields_used.get_mut(dno))
            {
                *used = true;
            }
        }

        let mut diagnostics = Vec::new();
        for (dno, datum) in datums.iter().enumerate() {
            let Some(Datum::Rec(rec)) = &datum.node else {
                continue;
            };
            let unassigned = !assigned.get(dno).copied().unwrap_or(true);
            let used = fields_used.get(dno).copied().unwrap_or(false);
            // Variables of the body, not `NEW`, `OLD` and parameters, on line 0.
            let in_call = calls
                .iter()
                .any(|call| call.contains(&rec.refname.to_lowercase()));
            if rec.lineno <= 0 || rec.default_val.is_some() || !unassigned || !used || in_call {
                continue;
            }
            let Some(range) = plpgsql
                .locations()
                .variables
                .get(dno)
                .and_then(|variable| variable.name)
                .filter(|range| Self::is_declared_record(ctx.sql(), *range))
            else {
                continue;
            };
            let name = &rec.refname;
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(range),
                    markup! { "The record "<Emphasis>{name}</Emphasis>" is never assigned, but its fields are used." },
                )
                .detail(None, "A record has no fields until a row is assigned to it, so PL/pgSQL fails where a field is used.")
                .note("Assign a row to the record before using its fields, or remove it."),
            );
        }
        diagnostics
    }
}

impl NoUnassignedRecord {
    /// Whether the variable whose name is at `name` in the statement `sql` is declared as a
    /// `record`, like `r record;`. libpg_query compiles a variable of any type outside
    /// `pg_catalog` as a record too, but one of a composite type has fields that are `NULL` until
    /// it is assigned. A declaration that the text doesn't show plainly isn't one.
    fn is_declared_record(sql: Option<&str>, name: TextRange) -> bool {
        let Some(declaration) = sql.and_then(|sql| sql.get(usize::from(name.end())..)) else {
            return false;
        };
        let declared = declaration.split(';').next().unwrap_or_default().trim();
        declared.eq_ignore_ascii_case("record")
            || declared.eq_ignore_ascii_case("pg_catalog.record")
    }
}
