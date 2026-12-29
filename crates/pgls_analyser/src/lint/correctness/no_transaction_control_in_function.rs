use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::p_lpg_sql_stmt::Node};

declare_lint_rule! {
    /// Transaction control that PL/pgSQL rejects when it runs.
    ///
    /// Only a procedure or a `DO` block can end its transaction with `COMMIT` or `ROLLBACK`, and
    /// only outside a block with an `EXCEPTION` clause. The rule reports what fails whenever the
    /// statement runs:
    ///
    /// - `COMMIT` or `ROLLBACK` in a function. A function always runs inside the transaction of
    ///   the statement that calls it ([`_SPI_commit`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L238)).
    /// - `COMMIT` or `ROLLBACK` in the body of a block with an `EXCEPTION` clause, at any depth.
    ///   The block runs in a subtransaction, which can't be committed or rolled back on its own
    ///   ([`_SPI_commit`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L253)).
    ///   The statements of the exception handlers run after the subtransaction ended.
    /// - A SQL statement that controls transactions, like `START TRANSACTION`, `SAVEPOINT`,
    ///   `RELEASE SAVEPOINT` or `PREPARE TRANSACTION`, anywhere in PL/pgSQL
    ///   ([`_SPI_execute_plan`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2646)).
    ///   A block with an `EXCEPTION` clause does what a savepoint would.
    /// - A transaction command, `COMMIT` and `ROLLBACK` too, in a constant string of `EXECUTE`,
    ///   like `EXECUTE 'COMMIT'`, also in a procedure
    ///   ([`exec_stmt_dynexecute`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4530)).
    ///
    /// Postgres accepts the function, so the mistake only shows when the statement runs. A
    /// procedure or `DO` block that runs inside a transaction block, or is called by a function,
    /// can't end the transaction either; that depends on the caller, and isn't reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function archive_orders() returns void language plpgsql as $$
    /// begin
    ///   insert into orders_archive select * from orders;
    ///   commit;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create procedure archive_orders() language plpgsql as $$
    /// begin
    ///   insert into orders_archive select * from orders;
    ///   commit;
    /// end
    /// $$;
    /// ```
    ///
    pub NoTransactionControlInFunction {
        version: "next",
        name: "noTransactionControlInFunction",
        severity: Severity::Error,
        recommended: true,
        sources: &[
            RuleSource::PlpgsqlCheck("commit-in-function"),
            RuleSource::PlpgsqlCheck("commit-in-subtransaction"),
            RuleSource::PlpgsqlCheck("sql-transaction-stmt"),
        ],
    }
}

impl LinterRule for NoTransactionControlInFunction {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        // Procedures and `DO` blocks may end the transaction, when they don't run inside one.
        let is_function =
            matches!(ctx.stmt(), NodeEnum::CreateFunctionStmt(create) if !create.is_procedure);
        let flow = &plpgsql.flow().statements;
        let queries = plpgsql.queries();
        let dynamic = plpgsql.dynamic_queries();
        let mut diagnostics = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            let command = match &stmt.node {
                Some(Node::StmtCommit(_)) => "COMMIT",
                Some(Node::StmtRollback(_)) => "ROLLBACK",
                Some(Node::StmtExecsql(_)) => {
                    if matches!(
                        queries.get(index).and_then(Option::as_deref),
                        Some(NodeEnum::TransactionStmt(_))
                    ) {
                        let span = plpgsql.statement_range(index);
                        diagnostics.push(
                            LinterDiagnostic::new(
                                rule_category!(),
                                span,
                                markup! { "PL/pgSQL can't run this transaction command." },
                            )
                            .detail(
                                None,
                                "It fails when it runs: in PL/pgSQL, only COMMIT and ROLLBACK of a procedure control the transaction.",
                            )
                            .note("Use a block with an EXCEPTION clause to roll back part of the work."),
                        );
                    }
                    continue;
                }
                Some(Node::StmtDynexecute(_)) => {
                    let commands = dynamic
                        .get(index)
                        .into_iter()
                        .flatten()
                        .filter(|query| matches!(*query.root, NodeEnum::TransactionStmt(_)));
                    diagnostics.extend(commands.map(|query| {
                        LinterDiagnostic::new(
                            rule_category!(),
                            Some(query.range),
                            markup! { "EXECUTE can't run a transaction command." },
                        )
                        .detail(
                            None,
                            "It fails when it runs, also in a procedure: PL/pgSQL doesn't run transaction commands as dynamic SQL.",
                        )
                        .note("Run COMMIT or ROLLBACK as statements of a procedure, or use a block with an EXCEPTION clause to roll back part of the work.")
                    }));
                    continue;
                }
                _ => continue,
            };
            let in_subtransaction = flow.get(index).is_some_and(|flow| flow.in_subtransaction);
            let diagnostic = if is_function {
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { {command}" can't run in a function." },
                )
                .detail(
                    None,
                    "A function runs inside the transaction of the statement that calls it, so it can't end it.",
                )
                .note("Make it a procedure, or let the caller end the transaction.")
            } else if in_subtransaction {
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { {command}" can't run in a block with an EXCEPTION clause." },
                )
                .detail(
                    None,
                    "The block runs in a subtransaction, which can't end the transaction.",
                )
                .note("Move it out of the block, or into an exception handler.")
            } else {
                continue;
            };
            diagnostics.push(diagnostic);
        }
        diagnostics
    }
}
