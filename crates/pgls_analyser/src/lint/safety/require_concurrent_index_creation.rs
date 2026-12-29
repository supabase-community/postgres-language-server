use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, fix};
use pgls_analyse::{FixKind, RuleSource, declare_lint_rule};
use pgls_catalog::RelationKind;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::Token;

declare_lint_rule! {
    /// Creating indexes non-concurrently can lock the table for writes.
    ///
    /// When creating an index on an existing table, using CREATE INDEX without CONCURRENTLY will lock the table
    /// against writes for the duration of the index build. This can cause downtime in production systems.
    /// Use CREATE INDEX CONCURRENTLY to build the index without blocking concurrent operations.
    ///
    /// The fix adds `CONCURRENTLY` where the statement surely runs outside a transaction block, and
    /// not on partitioned tables, which Postgres can't index concurrently. Without migration
    /// section markers, we don't know whether the migration tool runs the file in a transaction: a
    /// file with more than one statement gets no fix, and the fix is unsafe in a file with a single
    /// statement.
    ///
    /// Create the index of a large partitioned table with `ON ONLY`, which only takes a moment and
    /// isn't reported, then build the index of each partition concurrently and attach it.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// CREATE INDEX users_email_idx ON users (email);
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// CREATE INDEX CONCURRENTLY users_email_idx ON users (email);
    /// ```
    ///
    pub RequireConcurrentIndexCreation {
        version: "0.15.0",
        name: "requireConcurrentIndexCreation",
        severity: Severity::Warning,
        fix_kind: FixKind::Safe,
        recommended: true,
        applies_to: pgls_analyse::AppliesTo::Migration,
        sources: &[RuleSource::Squawk("require-concurrent-index-creation")],
    }
}

impl LinterRule for RequireConcurrentIndexCreation {
    type Options = ();

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let mut diagnostics = Vec::new();

        let pgls_query::NodeEnum::IndexStmt(stmt) = &ctx.stmt() else {
            return diagnostics;
        };

        // Concurrent indexes are safe
        if stmt.concurrent {
            return diagnostics;
        }

        // An index on a table created earlier in the transaction doesn't block anyone.
        let Some(relation) = &stmt.relation else {
            return diagnostics;
        };
        if ctx.is_new_relation(relation) {
            return diagnostics;
        }
        let table = ctx
            .catalog()
            .relation_of(relation, ctx.session().search_path())
            .found();
        let is_partitioned = table
            .as_ref()
            .is_some_and(|table| table.kind == RelationKind::PartitionedTable);
        // `ON ONLY` builds no index on the partitions, and the table itself has no rows. A table
        // that isn't known is most likely partitioned, as `ONLY` has no effect on others.
        if !relation.inh && (is_partitioned || table.is_none()) {
            return diagnostics;
        }

        diagnostics.push(
            LinterDiagnostic::new(
                rule_category!(),
                None,
                markup! {
                    "Creating an index non-concurrently blocks writes to the table."
                },
            )
            .detail(None, if ctx.in_do_block() {
                "CREATE INDEX CONCURRENTLY can't run in a DO block. Create the index outside of it to build it concurrently."
            } else if is_partitioned {
                "Postgres can't create the index of a partitioned table concurrently. Create it with ON ONLY, then build the index of each partition concurrently and attach it with ALTER INDEX ... ATTACH PARTITION."
            } else {
                "Use CREATE INDEX CONCURRENTLY to avoid blocking concurrent operations on the table."
            })
            .maybe_fix(
                (!is_partitioned)
                    .then(|| fix::add_concurrently(ctx, &[Token::Index]))
                    .flatten(),
            ),
        );

        diagnostics
    }
}
