use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeRef;
use pgls_query::protobuf::{p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt};
use pgls_resolve::FindingKind;
use pgls_text_size::{TextRange, TextSize};

declare_lint_rule! {
    /// A column does not exist on the relation or record it is taken from.
    ///
    /// Columns are resolved against the relations in scope: tables, views, subqueries, CTEs,
    /// functions in `FROM`, and the parameters of SQL functions. In a PL/pgSQL function, a field
    /// of a parameter or variable of a composite type, or of a `%ROWTYPE` variable, fails when
    /// the statement runs: `record "p" has no field "x"`, and so does a field of `NEW` or `OLD`
    /// in a trigger function that the table of its triggers doesn't have, where all of them are
    /// on one table and fire for each row. The fields of `record` variables aren't checked.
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
            .map(|plpgsql| Self::trigger_row_fields(ctx, plpgsql))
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
    /// The fields of `NEW` and `OLD` that a trigger function reads or assigns, but the table of
    /// its triggers doesn't have, see [`PlpgsqlFunctionContext::trigger_relation`]. PL/pgSQL
    /// raises `record "new" has no field "x"` when it runs the statement ([`exec_eval_datum`]).
    ///
    /// Cost: [`PlpgsqlFunctionContext::trigger_relation`], and a parse and scan of each
    /// expression of the body of a trigger function whose table is known.
    ///
    /// [`exec_eval_datum`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5288
    fn trigger_row_fields(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext<'_>,
    ) -> Vec<LinterDiagnostic> {
        let Some(relation) = plpgsql.trigger_relation(ctx.file_context()) else {
            return Vec::new();
        };
        let Some(columns) = &relation.columns else {
            return Vec::new();
        };
        // The system columns are fields of a row of a table too.
        const SYSTEM_COLUMNS: &[&str] = &["tableoid", "ctid", "xmin", "xmax", "cmin", "cmax"];
        let function = plpgsql.function();
        let records: Vec<&str> = [function.new_varno, function.old_varno]
            .into_iter()
            .filter_map(|dno| function.datums.get(usize::try_from(dno).ok()?)?.name())
            .collect();
        let missing = |record: &str, field: &str| {
            records.contains(&record)
                && !SYSTEM_COLUMNS.contains(&field)
                && !columns.iter().any(|column| column.name == field)
        };
        let table = &relation.name;
        let diagnostic = |span: Option<TextRange>, record: &str, field: &str| {
            LinterDiagnostic::new(
                rule_category!(),
                span,
                markup! { "Column "<Emphasis>{field}</Emphasis>" does not exist on "<Emphasis>{record}</Emphasis>"." },
            )
            .detail(None, format!("{record} is a row of {table}, the table of the triggers that run the function, which has no column {field}. PL/pgSQL fails when it runs the statement."))
        };
        let mut diagnostics = Vec::new();
        // The targets of assignments, like `new.total := 0`.
        for (index, stmt) in function.statements().enumerate() {
            let Some(Stmt::StmtAssign(assign)) = &stmt.node else {
                continue;
            };
            let Some(Datum::Recfield(field)) = usize::try_from(assign.varno)
                .ok()
                .and_then(|dno| function.datums.get(dno))
                .and_then(|datum| datum.node.as_ref())
            else {
                continue;
            };
            let record = usize::try_from(field.recparentno)
                .ok()
                .and_then(|dno| function.datums.get(dno))
                .and_then(|datum| datum.name());
            if let Some(record) = record
                && missing(record, &field.fieldname)
            {
                diagnostics.push(diagnostic(
                    plpgsql.statement_range(index),
                    record,
                    &field.fieldname,
                ));
            }
        }
        // The fields that the queries and expressions read, like `new.total` in `new.total > 0`.
        let Some(locations) = plpgsql.locations() else {
            return diagnostics;
        };
        let embedded = locations
            .statements
            .iter()
            .flat_map(|statement| &statement.expressions)
            .filter_map(|expression| expression.statement.as_ref());
        for embedded in embedded {
            let Some(root) = pgls_query::parse(&embedded.sql)
                .ok()
                .and_then(|parsed| parsed.into_root())
            else {
                continue;
            };
            // A FROM item of the name makes `new.x` its column.
            let shadowed = |record: &str| {
                root.iter().any(|node| match node {
                    NodeRef::RangeVar(range_var) => {
                        range_var.relname == record
                            || range_var
                                .alias
                                .as_ref()
                                .is_some_and(|alias| alias.aliasname == record)
                    }
                    NodeRef::RangeSubselect(subselect) => subselect
                        .alias
                        .as_ref()
                        .is_some_and(|alias| alias.aliasname == record),
                    NodeRef::RangeFunction(function) => function
                        .alias
                        .as_ref()
                        .is_some_and(|alias| alias.aliasname == record),
                    NodeRef::CommonTableExpr(cte) => cte.ctename == record,
                    _ => false,
                })
            };
            for node in root.iter() {
                let NodeRef::ColumnRef(column) = node else {
                    continue;
                };
                let [record, field] = column.fields.as_slice() else {
                    continue;
                };
                let (Some(record), Some(field)) = (record.string_value(), field.string_value())
                else {
                    continue;
                };
                if !missing(record, field) || shadowed(record) {
                    continue;
                }
                let span =
                    TextSize::try_from(usize::try_from(column.location).unwrap_or(usize::MAX))
                        .ok()
                        .and_then(|start| {
                            let len =
                                embedded.sql.get(usize::from(start)..)?.find(field)? + field.len();
                            Some(
                                embedded.source_range(TextRange::at(
                                    start,
                                    TextSize::try_from(len).ok()?,
                                )),
                            )
                        });
                diagnostics.push(diagnostic(
                    span.or_else(|| plpgsql.body_range()),
                    record,
                    field,
                ));
            }
        }
        diagnostics
    }
}
