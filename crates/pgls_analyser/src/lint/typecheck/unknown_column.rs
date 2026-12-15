use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::TypeKind;
use pgls_catalog::typing::{Type, format_type, lookup_rowtype_domain};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{
    PLpgSqlTrigtype, p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_resolve::FindingKind;

declare_lint_rule! {
    /// A column does not exist on the relation or record it is taken from.
    ///
    /// Columns are resolved against the relations in scope: tables, views, subqueries, CTEs,
    /// functions in `FROM`, and the parameters of SQL functions. In a PL/pgSQL function, a field
    /// of a parameter or variable of a composite type, a domain over one, or of a `%ROWTYPE`
    /// variable, that a statement reads or assigns, like `v.x := 1`, fails when the statement
    /// runs: `record "v" has no field "x"`, and so does a field of `NEW` or `OLD` in a trigger
    /// function that the table of its triggers doesn't have, where all of them are on one table
    /// and fire for each row. The fields of `record` variables aren't checked.
    ///
    /// Postgres raises `42703 undefined_column` for these statements.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table users (id int8, name text);
    /// select email from users;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table users (id int8, name text);
    /// select name from users;
    /// ```
    ///
    pub UnknownColumn {
        version: "0.27.0",
        name: "unknownColumn",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("record-no-field")],
    }
}

impl LinterRule for UnknownColumn {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::StatementAndPlpgsqlFunction;

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let mut diagnostics = ctx
            .plpgsql()
            .map(|plpgsql| Self::assigned_fields(ctx, plpgsql))
            .unwrap_or_default();
        diagnostics.extend(ctx.findings().filter_map(|finding| match &finding.kind {
                FindingKind::UnknownColumn { relation, column } => {
                    Some(match relation {
                        Some(relation) => LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column "<Emphasis>{column}</Emphasis>" does not exist on "<Emphasis>{relation}</Emphasis>"." },
                        ),
                        None => LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column "<Emphasis>{column}</Emphasis>" does not exist." },
                        ),
                    })
                }
                _ => None,
            }));
        diagnostics
    }
}

impl UnknownColumn {
    /// The fields that the statements of a PL/pgSQL function assign but their record doesn't
    /// have, like `v.nope := 1` or `select ... into v.nope`, where `v` is `NEW` or `OLD` of a
    /// trigger function whose table is known, see [`PlpgsqlFunctionContext::trigger_relation`],
    /// or a record whose row type is certain, see [`PlpgsqlFunctionContext::datum_types`]: a
    /// variable or parameter of a composite type, a domain over one, or `%ROWTYPE`. PL/pgSQL
    /// raises `record "v" has no field "nope"` when it runs the statement ([`exec_assign_value`]),
    /// which assigns its targets also when no row comes. The targets of assignments aren't SQL;
    /// the fields that the statements and expressions of the body read are findings of their
    /// resolution, which knows these types too.
    ///
    /// Cost: a pass over the statements of the body, [`PlpgsqlFunctionContext::datum_types`] and
    /// [`PlpgsqlFunctionContext::trigger_relation`] once, and a type lookup per field target,
    /// one more per domain.
    ///
    /// [`exec_assign_value`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5185
    fn assigned_fields(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext<'_>,
    ) -> Vec<LinterDiagnostic> {
        let function = plpgsql.function();
        let datum = |dno: usize| function.datums.get(dno)?.node.as_ref();
        // The fields of records that each statement assigns, with the record.
        let field_targets: Vec<(usize, usize, &str)> = function
            .statements()
            .enumerate()
            // A `FOREACH` loop assigns its variable only for each element of the array.
            .filter(|(_, stmt)| !matches!(stmt.node, Some(Stmt::StmtForeachA(_))))
            .flat_map(|(index, stmt)| {
                stmt.targets()
                    .into_iter()
                    // The fields of a row, like `INTO a, b`.
                    .flat_map(|target| match function.datums.get(target) {
                        Some(row) if matches!(row.node, Some(Datum::Row(_))) => row.members(),
                        _ => vec![target],
                    })
                    .filter_map(move |target| match datum(target)? {
                        Datum::Recfield(field) => Some((
                            index,
                            usize::try_from(field.recparentno).ok()?,
                            field.fieldname.as_str(),
                        )),
                        _ => None,
                    })
            })
            .collect();
        if field_targets.is_empty() {
            return Vec::new();
        }

        let file_context = ctx.file_context();
        let catalog = ctx.catalog();
        // `NEW` and `OLD`, which only trigger functions for `INSERT`, `UPDATE` and `DELETE` have:
        // libpg_query writes 0 for those of other functions.
        let dml_trigger = function.fn_is_trigger() == PLpgSqlTrigtype::PlpgsqlDmlTrigger;
        let triggers = [function.new_varno, function.old_varno]
            .map(|dno| usize::try_from(dno).ok().filter(|_| dml_trigger));
        let relation = plpgsql.trigger_relation(file_context);
        let types = plpgsql.datum_types(file_context);
        // The system columns are fields of every row.
        const SYSTEM_COLUMNS: &[&str] = &["tableoid", "ctid", "xmin", "xmax", "cmin", "cmax"];
        let mut diagnostics = Vec::new();
        for (index, record, field) in field_targets {
            let Some(name) = function.datums.get(record).and_then(|datum| datum.name()) else {
                continue;
            };
            if SYSTEM_COLUMNS.contains(&field) {
                continue;
            }
            let detail = if triggers.contains(&Some(record)) {
                let Some(relation) = &relation else {
                    continue;
                };
                let Some(columns) = &relation.columns else {
                    continue;
                };
                if columns.iter().any(|column| column.name == field) {
                    continue;
                }
                let table = &relation.name;
                format!(
                    "{name} is a row of {table}, the table of the triggers that run the function, which has no column {field}. PL/pgSQL fails when it runs the statement."
                )
            } else {
                let Some(Some(Type::Named(id))) = types.get(record) else {
                    continue;
                };
                let row_type = catalog
                    .type_by_id(id)
                    .found()
                    .and_then(|info| lookup_rowtype_domain(catalog, info))
                    .filter(|info| info.kind == Some(TypeKind::Composite));
                let Some(fields) = row_type.as_ref().and_then(|info| info.attributes.as_ref())
                else {
                    continue;
                };
                if fields.iter().any(|column| column.name == field) {
                    continue;
                }
                let ty = format_type(catalog, &Type::Named(id.clone())).unwrap_or_default();
                format!(
                    "{name} is of type {ty}, which has no field {field}. PL/pgSQL fails when it runs the statement."
                )
            };
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { "Column "<Emphasis>{field}</Emphasis>" does not exist on "<Emphasis>{name}</Emphasis>"." },
                )
                .detail(None, detail),
            );
        }
        diagnostics
    }
}
