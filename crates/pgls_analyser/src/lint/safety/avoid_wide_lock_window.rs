use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::LockMode;
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window.
    ///
    /// When a transaction holds an ACCESS EXCLUSIVE lock on one table and acquires
    /// another on a different table, both locks are held until the transaction commits.
    /// This increases the chance of blocking concurrent operations and causing downtime.
    ///
    /// Split the operations into separate transactions to minimize the lock window.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// Acquiring locks on multiple tables in the same transaction:
    /// ```sql,expect_diagnostic
    /// ALTER TABLE users ADD COLUMN email TEXT;
    /// ALTER TABLE orders ADD COLUMN total NUMERIC;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select 1;
    /// ```
    ///
    pub AvoidWideLockWindow {
        version: "0.25.0",
        name: "avoidWideLockWindow",
        severity: Severity::Warning,
        recommended: true,
        applies_to: pgls_analyse::AppliesTo::Migration,
        sources: &[RuleSource::Pgfence("wide-lock-window")],
    }
}

impl LinterRule for AvoidWideLockWindow {
    type Options = ();

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let mut diagnostics = vec![];

        let tx_state = ctx.session();
        if tx_state.access_exclusive_tables().len() == 0 {
            return diagnostics;
        }

        // The first table that the statement locks ACCESS EXCLUSIVE and that isn't locked yet,
        // e.g. the partition of `DETACH PARTITION` after the one of the table.
        let current_table = match ctx.stmt() {
            // Another ALTER TABLE of the parent locked the partitions that it detaches.
            pgls_query::NodeEnum::AlterTableStmt(stmt)
                if !(only_detaches(ctx.stmt())
                    && stmt.relation.as_ref().is_some_and(|relation| {
                        let (schema, name) = ctx
                            .catalog()
                            .relation_name_of(relation, tx_state.search_path());
                        tx_state.may_hold_access_exclusive_on_partitions_of(&schema, &name)
                    })) =>
            {
                tx_state
                    .table_locks(ctx.stmt(), ctx.catalog())
                    .into_iter()
                    .filter(|lock| lock.mode == LockMode::AccessExclusive)
                    .map(|lock| (lock.schema, lock.name))
                    .find(|(schema, name)| !tx_state.holds_access_exclusive_on(schema, name))
            }
            _ => None,
        };

        if let Some((schema, name)) = current_table {
            let full_name = format!("{schema}.{name}");
            diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        None,
                        markup! {
                            "Acquiring a lock on "<Emphasis>{full_name}</Emphasis>" while already holding ACCESS EXCLUSIVE locks on other tables."
                        },
                    )
                    .detail(
                        None,
                        "This widens the lock window. Split into separate transactions to minimize lock duration.",
                    ),
                );
        }

        diagnostics
    }
}

/// Whether the `ALTER TABLE` only detaches partitions.
fn only_detaches(stmt: &pgls_query::NodeEnum) -> bool {
    stmt.alter_table_commands()
        .all(|cmd| cmd.subtype() == pgls_query::protobuf::AlterTableType::AtDetachPartition)
}
