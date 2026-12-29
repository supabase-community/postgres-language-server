use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::lookup_rowtype_domain;
use pgls_catalog::{Lookup, TypeKind};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, QualifiedName};

declare_lint_rule! {
    /// Composite `OUT` parameters of a PL/pgSQL function or procedure with other `OUT` parameters.
    ///
    /// A PL/pgSQL function returns its `OUT` parameters as one row. When one of several is itself
    /// of a composite type, a caller can't assign the result to its own variables with a simple
    /// expression: PL/pgSQL evaluates the call as a query, which is many times slower in a loop.
    /// Return the composite value as the only `OUT` parameter, or its fields as parameters of
    /// their own.
    ///
    /// The rule needs the catalog to tell a composite type: a table's row type, a type created
    /// with `CREATE TYPE ... AS (...)`, or a domain over one, which PL/pgSQL compiles as a record
    /// too ([`build_datatype`]).
    ///
    /// [`build_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1974
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create type point2 as (x int, y int);
    ///
    /// create function bounds(out lower point2, out count int) language plpgsql as $$
    /// begin
    ///   lower := row(0, 0);
    ///   count := 0;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create type point2 as (x int, y int);
    ///
    /// create function lower_bound(out lower point2) language plpgsql as $$
    /// begin
    ///   lower := row(0, 0);
    /// end
    /// $$;
    /// ```
    ///
    pub NoCompositeOutParameter {
        version: "next",
        name: "noCompositeOutParameter",
        severity: Severity::Information,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("composite-out-not-single")],
    }
}

impl LinterRule for NoCompositeOutParameter {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let NodeEnum::CreateFunctionStmt(create) = ctx.stmt() else {
            return Vec::new();
        };
        let outputs = plpgsql.function().output_parameters();
        // A procedure returns a row even for one `OUT` parameter, but its caller assigns the
        // fields of the row, like those of several.
        if outputs.len() < 2 && !create.is_procedure {
            return Vec::new();
        }
        outputs
            .into_iter()
            .filter_map(|dno| {
                let Some(NodeEnum::FunctionParameter(parameter)) =
                    create.parameters.get(dno)?.node.as_ref()
                else {
                    return None;
                };
                let type_name = parameter.arg_type.as_ref()?;
                if !type_name.array_bounds.is_empty() || type_name.pct_type {
                    return None;
                }
                let name = QualifiedName::of_type_name(type_name)?;
                let Lookup::Found(type_info) =
                    ctx.catalog()
                        .type_(name.schema, name.name, ctx.session().search_path())
                else {
                    return None;
                };
                let row_type = lookup_rowtype_domain(ctx.catalog(), type_info)?;
                if row_type.kind != Some(TypeKind::Composite) {
                    return None;
                }
                let parameter_name = plpgsql.function().datums.get(dno)?.name()?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.parameter_range(dno, ctx.tokens()),
                        markup! { "The composite parameter "<Emphasis>{parameter_name}</Emphasis>" is one of several OUT parameters." },
                    )
                    .note("Callers can't assign the result with a simple expression, which makes calling the function slow. Make it the only OUT parameter, or return its fields as parameters."),
                )
            })
            .collect()
    }
}
