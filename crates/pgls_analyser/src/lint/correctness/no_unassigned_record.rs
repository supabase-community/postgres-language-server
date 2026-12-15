use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::FoldedConstant;
use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlStmt, p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query_ext::plpgsql_flow::{LastAssignment, PlpgsqlFlow};
use pgls_resolve::{Reference, ResolveParams};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// A `record` variable of a PL/pgSQL function or `DO` block whose fields are used before it is assigned.
    ///
    /// A variable declared `record` has no fields until a row is assigned to it, by `:=`,
    /// `INTO`, `FETCH`, a `FOR` loop or a `CALL`, and loses them when its block starts again
    /// ([`exec_stmt_block`]) and when `NULL` is assigned to it ([`exec_move_row`]). A record
    /// named in a `CALL` may be passed to an output parameter, and isn't reported. Reading or
    /// assigning one of its fields before, also in the default of a variable declared after it,
    /// which its block assigns after resetting the record, and returning it by `RETURN NEXT`
    /// ([`exec_stmt_return_next`]) fail with `55000 object_not_in_prerequisite_state`,
    /// `record "r" is not assigned yet` ([`instantiate_empty_record_variable`]). The rule
    /// reports records that nothing assigns, so that every use of their fields fails, at their
    /// declaration, and the statements and defaults that use a record that no statement assigns
    /// a row on any path to their first run, see [`PlpgsqlFlow::last_assignment_on_first_visit`],
    /// like a read in a loop before the statement of the loop that assigns the record. A record
    /// assigned on only some of the paths, like in an `IF` before, or after an `IF` in a loop that
    /// the use is in, may be assigned there, and isn't reported. A variable of a composite type
    /// isn't reported: its fields are `NULL` until it is assigned.
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1729
    /// [`exec_move_row`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6922
    /// [`exec_stmt_return_next`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3405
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
    /// ```sql,expect_diagnostic
    /// create function names() returns setof record language plpgsql as $$
    /// declare
    ///   r record;
    /// begin
    ///   select 'x' as name into r;
    ///   r := null;
    ///   return next r;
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
        // The statements that assign `NULL` to a record, like `r := NULL`, sorted, which leaves it
        // without a row.
        let mut nulls = Vec::new();
        // The statements that use a record, with the record and how: those that assign a field
        // of it, like `r.f := 1`, and those that return it, like `RETURN NEXT r`.
        let mut uses = Vec::new();
        // The block that declares each datum, by `dno`, as the index of its statement: `None` for
        // the function's block.
        let mut blocks = vec![None; datums.len()];
        // libpg_query doesn't know which arguments of a `CALL` are output parameters, so any
        // record named in a `CALL` may be assigned.
        let mut calls: Vec<String> = Vec::new();
        for (index, stmt) in statements.iter().enumerate() {
            match &stmt.node {
                Some(Stmt::StmtCall(call)) => {
                    if let Some(expr) = &call.expr {
                        calls.push(expr.query.to_lowercase());
                    }
                }
                Some(Stmt::StmtAssign(assign)) => {
                    let is_record = usize::try_from(assign.varno)
                        .ok()
                        .and_then(|dno| datums.get(dno))
                        .is_some_and(|datum| matches!(datum.node, Some(Datum::Rec(_))));
                    if is_record
                        && assign.expr.as_ref().and_then(|expr| expr.constant())
                            == Some(FoldedConstant::Null)
                    {
                        nulls.push(index);
                    }
                }
                Some(Stmt::StmtReturnNext(next)) => {
                    if let Ok(record) = usize::try_from(next.retvarno) {
                        uses.push((index, record, RecordUse::Returned));
                    }
                }
                Some(Stmt::StmtBlock(block)) => {
                    for dno in &block.initvarnos {
                        if let Some(declared) = usize::try_from(*dno)
                            .ok()
                            .and_then(|dno| blocks.get_mut(dno))
                        {
                            *declared = Some(index);
                        }
                    }
                }
                _ => {}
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
                        uses.push((index, record, RecordUse::FieldAssigned));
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

        // The name of each record that may be reported, by `dno`, and whether a statement
        // assigns it.
        let mut declared = vec![None; datums.len()];
        let mut diagnostics = Vec::new();
        for (dno, datum) in datums.iter().enumerate() {
            let Some(Datum::Rec(rec)) = &datum.node else {
                continue;
            };
            // Variables of the body, not `NEW`, `OLD` and parameters, on line 0.
            let in_call = calls
                .iter()
                .any(|call| call.contains(&rec.refname.to_lowercase()));
            if rec.lineno <= 0 || rec.default_val.is_some() || in_call {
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
            let assigned = assignments
                .get(dno)
                .is_some_and(|assignments| !assignments.is_empty());
            if let Some(declared) = declared.get_mut(dno) {
                *declared = Some((name, assigned));
            }
            if assigned || !fields_used.get(dno).copied().unwrap_or(false) {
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

        // The defaults that read a field of a record that is assigned somewhere, but not before
        // them: the block that declares the record resets it before the default, or no statement
        // assigns it before the block of the default starts.
        let flow = plpgsql.flow();
        let no_assignments = Vec::new();
        let assignments_of = |dno: usize| assignments.get(dno).unwrap_or(&no_assignments);
        for read in plpgsql.usage().default_field_reads() {
            let Some((name, true)) = declared.get(read.datum).copied().flatten() else {
                continue;
            };
            let block = blocks.get(read.variable).copied().flatten();
            let unassigned = if blocks.get(read.datum).copied().flatten() == block {
                block.is_none_or(|block| {
                    flow.statements
                        .get(block)
                        .is_some_and(|statement| statement.reachable)
                })
            } else {
                block.is_some_and(|block| {
                    Self::is_unassigned_at(
                        flow,
                        &statements,
                        read.datum,
                        assignments_of(read.datum),
                        &nulls,
                        block,
                    )
                })
            };
            let Some(variable) = datums.get(read.variable) else {
                continue;
            };
            let Some(range) = plpgsql
                .locations()
                .variables
                .get(read.variable)
                .and_then(|location| location.name)
            else {
                continue;
            };
            if !unassigned || !Self::reads_field(ctx, plpgsql, variable.default_value(), read.datum)
            {
                continue;
            }
            let variable = variable.name().unwrap_or_default();
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(range),
                    markup! { "The record "<Emphasis>{name}</Emphasis>" is not assigned yet where the default of "<Emphasis>{variable}</Emphasis>" uses its field." },
                )
                .detail(None, "A record has no fields until a row is assigned to it, and none is assigned to it before its block starts and runs this default, so PL/pgSQL fails there.")
                .note("Assign the variable in the body, after a row is assigned to the record."),
            );
        }

        // The statements that use a field of a record that is assigned somewhere, or return a
        // record, where no statement assigns it a row on any path to them.
        uses.extend(
            plpgsql
                .usage()
                .field_reads()
                .iter()
                .map(|read| (read.statement, read.datum, RecordUse::FieldRead)),
        );
        uses.retain(|&(_, record, kind)| {
            declared
                .get(record)
                .copied()
                .flatten()
                .is_some_and(|(_, assigned)| assigned || kind == RecordUse::Returned)
        });
        uses.sort_unstable();
        uses.dedup_by_key(|&mut (statement, record, kind)| {
            (statement, record, kind == RecordUse::Returned)
        });
        for (statement, record, kind) in uses {
            let Some((name, _)) = declared.get(record).copied().flatten() else {
                continue;
            };
            if !Self::is_unassigned_at(
                flow,
                &statements,
                record,
                assignments_of(record),
                &nulls,
                statement,
            ) || (kind == RecordUse::FieldRead
                && !statements.get(statement).is_some_and(|stmt| {
                    stmt.expressions()
                        .into_iter()
                        .any(|expr| Self::reads_field(ctx, plpgsql, Some(expr), record))
                }))
            {
                continue;
            }
            let range = plpgsql.statement_range(statement);
            diagnostics.push(match kind {
                RecordUse::Returned => LinterDiagnostic::new(
                    rule_category!(),
                    range,
                    markup! { "The record "<Emphasis>{name}</Emphasis>" is not assigned yet where it is returned." },
                )
                .detail(None, "A record has no fields until a row is assigned to it, and no statement before this one assigns it a row, so PL/pgSQL fails at its RETURN NEXT.")
                .note("Assign a row to the record before returning it."),
                RecordUse::FieldRead | RecordUse::FieldAssigned => LinterDiagnostic::new(
                    rule_category!(),
                    range,
                    markup! { "The record "<Emphasis>{name}</Emphasis>" is not assigned yet where its field is used." },
                )
                .detail(None, "A record has no fields until a row is assigned to it, and no statement before this one assigns it a row, so PL/pgSQL fails here.")
                .note("Assign a row to the record before using its fields."),
            });
        }
        diagnostics
    }
}

/// How a statement uses a record, see [`NoUnassignedRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RecordUse {
    /// The statement's target is a field of the record, like `r.f := 1`.
    FieldAssigned,
    /// An expression of the statement may read a field of the record, like `r.f`, see
    /// [`PlpgsqlUsage::field_reads`](pgls_resolve::PlpgsqlUsage::field_reads).
    FieldRead,
    /// The statement is a `RETURN NEXT` of the record.
    Returned,
}

impl NoUnassignedRecord {
    /// Whether the record `dno` has no row when control first reaches the statement `at`, which
    /// it can reach: no statement assigns it on any path to `at` since the function or its block
    /// started, or the last one assigns it `NULL`, which leaves a `record` without a row
    /// ([`exec_assign_value`] moves no row into it, [`exec_move_row`]). `assignments` are the
    /// statements that may assign the record, sorted, and `nulls` those that assign `NULL` to a
    /// record, sorted.
    ///
    /// Cost: [`PlpgsqlFlow::last_assignment_on_first_visit`].
    ///
    /// [`exec_assign_value`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5171
    /// [`exec_move_row`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6922
    fn is_unassigned_at(
        flow: &PlpgsqlFlow,
        statements: &[&PLpgSqlStmt],
        dno: usize,
        assignments: &[usize],
        nulls: &[usize],
        at: usize,
    ) -> bool {
        flow.statements
            .get(at)
            .is_some_and(|statement| statement.reachable)
            && match flow.last_assignment_on_first_visit(statements, dno, assignments, at) {
                LastAssignment::Initial => true,
                LastAssignment::Statement(index) => nulls.binary_search(&index).is_ok(),
                LastAssignment::Unknown => false,
            }
    }

    /// Whether `expr` reads a field of the record `dno`, as the resolver tells: not a column of
    /// a table aliased like the record, nor a function or table of a schema of its name.
    ///
    /// Cost: a resolution of `expr`.
    fn reads_field(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext,
        expr: Option<&PLpgSqlExpr>,
        dno: usize,
    ) -> bool {
        expr.is_some_and(|expr| {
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
