use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlReturnValue, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::Catalog;
use pgls_catalog::typing::{
    Decision, Type, format_type, lookup_rowtype_domain, resolve_unknown_outputs, type_is_rowtype,
};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node as Stmt;
use pgls_resolve::{ResultShape, ReturnMismatch};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// A PL/pgSQL function returns a row that doesn't match its declared result.
    ///
    /// A function that returns a composite type, like a table's row type, a domain over a
    /// composite type or several `OUT` parameters, fails when it returns a value that isn't a row ([`exec_stmt_return`]), unless
    /// the value is `NULL`. A row it returns with `RETURN` or `RETURN NEXT`, and the rows of
    /// `RETURN QUERY`, also of `RETURN QUERY EXECUTE` of a constant string, must have the declared
    /// columns: as many, and each of exactly the declared
    /// type, not one that converts to it ([`build_attrmap_by_position`]). Otherwise the function
    /// fails with `42804 datatype_mismatch` when the statement runs, also for a query that
    /// returns no rows. A `RETURN NEXT` of a single variable fails in a function whose rows have
    /// several columns ([`exec_stmt_return_next`]). A variable declared `record` has the type of
    /// the row assigned to it, which the rule knows where the assignment comes before the
    /// `RETURN` in the same list of statements.
    ///
    /// A value returned as a scalar result is converted like an assignment, and checked by
    /// `assignmentTypeMismatch`.
    ///
    /// [`exec_stmt_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3197
    /// [`exec_stmt_return_next`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3326
    /// [`build_attrmap_by_position`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/common/attmap.c#L75
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table typecheck_items (id bigint, name text);
    /// create function typecheck_items_named(prefix text) returns setof typecheck_items language plpgsql as $$
    /// begin
    ///   return query select id, name, 1 from typecheck_items where name like prefix || '%';
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table typecheck_items (id bigint, name text);
    /// create function typecheck_items_named(prefix text) returns setof typecheck_items language plpgsql as $$
    /// begin
    ///   return query select id, name from typecheck_items where name like prefix || '%';
    /// end
    /// $$;
    /// ```
    ///
    pub PlpgsqlReturnTypeMismatch {
        version: "next",
        name: "plpgsqlReturnTypeMismatch",
        severity: Severity::Error,
        recommended: true,
        sources: &[
            RuleSource::PlpgsqlCheck("return-composite-mismatch"),
            RuleSource::PlpgsqlCheck("return-query-structure"),
            RuleSource::PlpgsqlCheck("return-next-type"),
        ],
    }
}

impl LinterRule for PlpgsqlReturnTypeMismatch {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let file_context = ctx.file_context();
        let catalog = ctx.catalog();
        let Some(shape) = plpgsql.result(file_context) else {
            return Vec::new();
        };
        let mut diagnostics = Vec::new();
        if let ResultShape::Row { row, attributes } = shape {
            let types = plpgsql.datum_types(file_context);
            for returned in plpgsql.returns(file_context) {
                let range = plpgsql.statement_range(returned.statement);
                let (value, variable) = match returned.value {
                    PlpgsqlReturnValue::Variable(dno) => (
                        types.get(dno).cloned().flatten().or_else(|| {
                            plpgsql.record_type_at(dno, returned.statement, file_context)
                        }),
                        true,
                    ),
                    PlpgsqlReturnValue::Expression(value) if value.is_null() => (None, false),
                    PlpgsqlReturnValue::Expression(value) => (value.value_type().cloned(), false),
                };
                let Some(value) = &value else {
                    continue;
                };
                match type_is_rowtype(catalog, value) {
                    // PL/pgSQL checks the number of columns before the value, even if it is NULL.
                    Decision::Known(false) if returned.next && variable => {
                        if attributes.len() != 1 {
                            let columns = attributes.len();
                            diagnostics.push(
                                LinterDiagnostic::new(
                                    rule_category!(),
                                    range,
                                    markup! { "RETURN NEXT returns a single value, but each row of the function has "{columns}" columns." },
                                )
                                .note("Return a row of the declared columns."),
                            );
                        }
                    }
                    Decision::Known(false) => {
                        let Some(found) = format_type(catalog, value) else {
                            continue;
                        };
                        diagnostics.push(
                            LinterDiagnostic::new(
                                rule_category!(),
                                range,
                                markup! { "The function returns rows, but this value is of type "{found}"." },
                            )
                            .detail(None, "PL/pgSQL fails when a function that returns a composite type returns a value that isn't a row, unless it is NULL.")
                            .note("Return a row of the declared columns."),
                        );
                    }
                    Decision::Known(true) => {
                        let same_type =
                            matches!((value, row), (Type::Named(id), Some(row)) if id == row);
                        let Some(columns) = Self::columns(catalog, value).filter(|_| !same_type)
                        else {
                            continue;
                        };
                        if let Some(mismatch) = shape.row_mismatch(&columns) {
                            diagnostics.extend(Self::mismatch(catalog, range, &mismatch, "row"));
                        }
                    }
                    Decision::Unknown => {}
                }
            }
        }
        // The rows of a scalar result have one column, unless the type is a domain over a
        // composite type.
        let rows_known = match shape {
            ResultShape::Row { .. } => true,
            ResultShape::Scalar(Some(id)) => {
                type_is_rowtype(catalog, &Type::Named(id.clone())) == Decision::Known(false)
            }
            ResultShape::Scalar(None) => false,
        };
        let statements = plpgsql.function().statements().enumerate();
        for (index, stmt) in statements.filter(|_| rows_known) {
            let Some(Stmt::StmtReturnQuery(query)) = &stmt.node else {
                continue;
            };
            // `RETURN QUERY EXECUTE` returns the rows of each statement of the string.
            let outputs: Vec<_> = match &query.query {
                Some(query) => vec![(
                    plpgsql.statement_range(index),
                    plpgsql
                        .resolved(query, file_context)
                        .and_then(|query| query.output.as_ref()),
                )],
                None => plpgsql
                    .typed_dynamic_queries(index)
                    .iter()
                    .map(|query| {
                        (
                            Some(query.range),
                            plpgsql.dynamic_output(query, file_context),
                        )
                    })
                    .collect(),
            };
            for (range, output) in outputs {
                let Some(output) = output else {
                    continue;
                };
                // Postgres resolves literals of unknown type in the select list to `text`.
                let Some(columns) = resolve_unknown_outputs(catalog, output.columns()) else {
                    continue;
                };
                let columns: Vec<_> = columns.into_iter().map(|column| column.ty).collect();
                if let Some(mismatch) = shape.row_mismatch(&columns) {
                    diagnostics.extend(Self::mismatch(catalog, range, &mismatch, "query"));
                }
            }
        }
        diagnostics
    }
}

impl PlpgsqlReturnTypeMismatch {
    /// The types of the columns of a row of type `ty`, if they are known: those of a composite
    /// type, also through a domain over it, see [`lookup_rowtype_domain`]. A literal of unknown
    /// type in a `ROW` stays `unknown` ([`transformRowExpr`]), which matches no declared column
    /// type.
    ///
    /// [`transformRowExpr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L2188
    fn columns(catalog: &Catalog, ty: &Type) -> Option<Vec<Option<Type>>> {
        match ty {
            Type::Record(columns) => Some(
                columns
                    .iter()
                    .map(|column| match &column.ty {
                        Some(Type::UnknownLiteral) => {
                            catalog.builtin_type("unknown").map(Type::Named)
                        }
                        ty => ty.clone(),
                    })
                    .collect(),
            ),
            Type::Named(id) => Some(
                lookup_rowtype_domain(catalog, catalog.type_by_id(id).found()?)?
                    .attributes
                    .as_ref()?
                    .iter()
                    .map(|attribute| attribute.ty.clone())
                    .collect(),
            ),
            Type::UnknownLiteral => None,
        }
    }

    /// The diagnostic of a row, `what`, whose columns differ from the declared ones.
    fn mismatch(
        catalog: &Catalog,
        range: Option<TextRange>,
        mismatch: &ReturnMismatch,
        what: &str,
    ) -> Option<LinterDiagnostic> {
        let title = match mismatch {
            ReturnMismatch::ColumnCount { expected, found } => {
                let columns = if *found == 1 { "column" } else { "columns" };
                markup! {
                    "The "{what}" has "{found}" "{columns}", but the function returns "{expected}"."
                }
                .to_owned()
            }
            ReturnMismatch::ColumnType {
                position,
                expected,
                found,
            } => {
                let (Some(position), Some(expected), Some(found)) = (
                    position,
                    format_type(catalog, expected),
                    format_type(catalog, found),
                ) else {
                    return None;
                };
                markup! {
                    "Column "{position}" of the "{what}" is of type "{found}", but the function returns "{expected}"."
                }
                .to_owned()
            }
            ReturnMismatch::NoRows => return None,
        };
        Some(
            LinterDiagnostic::new(rule_category!(), range, title)
                .detail(
                    None,
                    "PL/pgSQL matches the columns by position, and each must be of exactly the declared type. It fails when the statement runs.",
                )
                .note("Return the declared columns, and cast those of another type."),
        )
    }
}
