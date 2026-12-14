use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{
    PLpgSqlStmt, p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query_ext::plpgsql_flow::LastAssignment;
use pgls_resolve::{PlpgsqlFieldRead, Reference, ResolveParams};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// A `record` variable of a PL/pgSQL function or `DO` block whose fields are used before it is assigned.
    ///
    /// A variable declared `record` has no fields until a row is assigned to it, by `:=`,
    /// `INTO`, `FETCH`, a `FOR` loop or a `CALL`, and loses them when its block starts again
    /// ([`exec_stmt_block`]). A record named in a `CALL` may be passed to an output parameter,
    /// and isn't reported. Reading or assigning one of its fields before fails with
    /// `55000 object_not_in_prerequisite_state`, `record "r" is not assigned yet`
    /// ([`instantiate_empty_record_variable`]). The rule reports records that nothing assigns,
    /// so that every use of their fields fails, at their declaration, and the statements that
    /// use a field of a record that no statement assigns on any path to their first run, see
    /// [`PlpgsqlFlow::last_assignment_on_first_visit`], like a read in a loop before the
    /// statement of the loop that assigns the record. A record assigned on only some of the paths,
    /// like in an `IF` before, or after an `IF` in a loop that the read is in, may be assigned
    /// there, and isn't reported. A variable of a composite type isn't reported: its fields are
    /// `NULL` until it is assigned.
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1729
    /// [`instantiate_empty_record_variable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7810
    /// [`PlpgsqlFlow::last_assignment_on_first_visit`]: pgls_query_ext::plpgsql_flow::PlpgsqlFlow::last_assignment_on_first_visit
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
    /// ```sql,expect_diagnostic
    /// create function last_name() returns text language plpgsql as $$
    /// declare
    ///   r record;
    /// begin
    ///   raise notice '%', r.name;
    ///   select 'x' as name into r;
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
        let statements: Vec<&PLpgSqlStmt> = plpgsql.function().statements().collect();
        // The statements that assign each datum, by `dno`, sorted: those whose targets are the
        // datum, or a row with it.
        let mut assignments = vec![Vec::new(); datums.len()];
        // The statements that assign a field of a record, with the record, like `r.f := 1`.
        let mut field_targets = Vec::new();
        // libpg_query doesn't know which arguments of a `CALL` are output parameters, so any
        // record named in a `CALL` may be assigned.
        let mut calls: Vec<String> = Vec::new();
        for (index, stmt) in statements.iter().enumerate() {
            if let Some(Stmt::StmtCall(call)) = &stmt.node
                && let Some(expr) = &call.expr
            {
                calls.push(expr.query.to_lowercase());
            }
            for dno in stmt.targets() {
                let Some(datum) = datums.get(dno) else {
                    continue;
                };
                let members = match datum.node {
                    Some(Datum::Row(_)) => datum.members(),
                    _ => Vec::new(),
                };
                for dno in std::iter::once(dno).chain(members) {
                    if let Some(Datum::Recfield(field)) =
                        datums.get(dno).and_then(|d| d.node.as_ref())
                        && let Ok(record) = usize::try_from(field.recparentno)
                    {
                        field_targets.push(PlpgsqlFieldRead {
                            statement: index,
                            datum: record,
                        });
                    }
                    if let Some(assignments) = assignments.get_mut(dno)
                        && assignments.last() != Some(&index)
                    {
                        assignments.push(index);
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

        // Where each record that is assigned somewhere is declared, if it may be reported.
        let mut declared = vec![None; datums.len()];
        let mut diagnostics = Vec::new();
        for (dno, datum) in datums.iter().enumerate() {
            let Some(Datum::Rec(rec)) = &datum.node else {
                continue;
            };
            let used = fields_used.get(dno).copied().unwrap_or(false);
            // Variables of the body, not `NEW`, `OLD` and parameters, on line 0.
            let in_call = calls
                .iter()
                .any(|call| call.contains(&rec.refname.to_lowercase()));
            if rec.lineno <= 0 || rec.default_val.is_some() || !used || in_call {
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
            if assignments
                .get(dno)
                .is_some_and(|assignments| !assignments.is_empty())
            {
                if let Some(declared) = declared.get_mut(dno) {
                    *declared = Some(name);
                }
                continue;
            }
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

        // The statements that use a field of a record that is assigned somewhere, but not before
        // them on any path to their first run.
        let flow = plpgsql.flow();
        field_targets.sort_unstable_by_key(|read| (read.statement, read.datum));
        let mut uses: Vec<PlpgsqlFieldRead> = plpgsql
            .usage()
            .field_reads()
            .iter()
            .chain(&field_targets)
            .copied()
            .filter(|read| declared.get(read.datum).is_some_and(Option::is_some))
            .collect();
        uses.sort_unstable_by_key(|read| (read.statement, read.datum));
        uses.dedup();
        for read in uses {
            let Some(name) = declared.get(read.datum).copied().flatten() else {
                continue;
            };
            let assignments = assignments
                .get(read.datum)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let unassigned = flow
                .statements
                .get(read.statement)
                .is_some_and(|statement| statement.reachable)
                && flow.last_assignment_on_first_visit(
                    &statements,
                    read.datum,
                    assignments,
                    read.statement,
                ) == LastAssignment::Initial;
            if !unassigned
                || !(field_targets
                    .binary_search_by_key(&(read.statement, read.datum), |target| {
                        (target.statement, target.datum)
                    })
                    .is_ok()
                    || Self::reads_field(ctx, plpgsql, statements.get(read.statement), read.datum))
            {
                continue;
            }
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(read.statement),
                    markup! { "The record "<Emphasis>{name}</Emphasis>" is not assigned yet where its field is used." },
                )
                .detail(None, "A record has no fields until a row is assigned to it, and no statement before this one assigns it, so PL/pgSQL fails here.")
                .note("Assign a row to the record before using its fields."),
            );
        }
        diagnostics
    }
}

impl NoUnassignedRecord {
    /// Whether an expression of `stmt` reads a field of the record `dno`, as the resolver tells:
    /// not a column of a table aliased like the record, nor a function or table of a schema of
    /// its name.
    ///
    /// Cost: a resolution of each expression of `stmt`.
    fn reads_field(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext,
        stmt: Option<&&PLpgSqlStmt>,
        dno: usize,
    ) -> bool {
        let Some(stmt) = stmt else {
            return false;
        };
        stmt.expressions().into_iter().any(|expr| {
            let (Some(resolved), Some(scope)) = (
                plpgsql.resolved(expr, ctx.file_context()),
                plpgsql.scope(expr),
            ) else {
                return false;
            };
            pgls_resolve::resolve(ResolveParams {
                stmt: &resolved.statement,
                catalog: ctx.catalog(),
                search_path: ctx.session().search_path(),
                function: Some(scope),
                transition_tables: plpgsql.transition_tables(ctx.file_context()),
                sql: None,
                collect_references: true,
                collect_lookups: false,
            })
            .references
            .iter()
            .any(|reference| matches!(reference, Reference::Field { record, .. } if *record == dno))
        })
    }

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
