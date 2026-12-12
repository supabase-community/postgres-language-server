//! The diagnostic for statements that Postgres can't run in a transaction block, shared by
//! `banConcurrentIndexCreationInTransaction` and `banNonTransactionalStatementInTransaction`.

use pgls_catalog::{NonTransactional, prevents_transaction_block};
use pgls_console::markup;
use pgls_diagnostics::Category;
use pgls_query::NodeEnum;

use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};

/// The statement, if Postgres can't run it in a transaction block, see
/// [`prevents_transaction_block`].
pub(crate) fn non_transactional_statement<R: LinterRule + 'static>(
    ctx: &LinterRuleContext<R>,
) -> Option<NonTransactional> {
    prevents_transaction_block(ctx.stmt(), ctx.catalog(), ctx.session().search_path())
}

/// The diagnostic for `statement`, if it runs in a transaction block or in a function body.
///
/// A statement is reported where it surely runs in a transaction block: between `BEGIN` and
/// `COMMIT`, and in a migration section that runs in a transaction or as one query with several
/// statements. It is also reported in the body of a function, procedure or `DO` block, which
/// Postgres never runs at the top level ([`_SPI_execute_plan`] doesn't pass the context that
/// makes `isTopLevel` true in [`standard_ProcessUtility`]), so
/// [`PreventInTransactionBlock`] rejects it even where the caller runs outside of a transaction
/// block. That includes the constant strings of `EXECUTE`. The transaction commands of a PL/pgSQL
/// body, like `EXECUTE 'COMMIT PREPARED ...'`, are left to `noTransactionControlInFunction`.
///
/// A statement with `CONCURRENTLY` is also reported where we only assume a transaction block: in
/// a file with several statements and without migration sections, which migration tools usually
/// run in a transaction. [`crate::fix::add_concurrently`] makes the same assumption, so the fixes
/// that add `CONCURRENTLY` never write a statement that is reported here. Other statements, like
/// `VACUUM`, are common in maintenance scripts that psql runs one statement at a time, so they
/// are only reported where the transaction block is known.
///
/// [`_SPI_execute_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2712
/// [`standard_ProcessUtility`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L553
/// [`PreventInTransactionBlock`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/transam/xact.c#L3673
pub(crate) fn transaction_block_diagnostic<R: LinterRule + 'static>(
    ctx: &LinterRuleContext<R>,
    category: &'static Category,
    statement: NonTransactional,
) -> Option<LinterDiagnostic> {
    let name = statement.statement;
    if let Some(function) = ctx.function() {
        if function.plpgsql.is_some() && matches!(ctx.stmt(), NodeEnum::TransactionStmt(_)) {
            return None;
        }
        return Some(if ctx.in_do_block() {
            LinterDiagnostic::new(
                category,
                None,
                markup! {
                    {name}" cannot be executed from a DO block."
                },
            )
            .detail(
                None,
                "Postgres runs the statements of a DO block like those of a function, as part of the DO, even outside of a transaction block. Run the statement outside of the DO block.",
            )
        } else {
            LinterDiagnostic::new(
                category,
                None,
                markup! {
                    {name}" cannot be executed from a function."
                },
            )
            .detail(
                None,
                "Postgres runs the statements of a function or procedure as part of the statement that calls it, even when a procedure is called outside of a transaction block. Run the statement outside of the function.",
            )
        });
    }

    let assumed = !ctx.knows_transaction();
    if !ctx.in_transaction() || (assumed && !statement.concurrently) {
        return None;
    }
    let diagnostic = LinterDiagnostic::new(
        category,
        None,
        markup! {
            {name}" cannot run inside a transaction block."
        },
    )
    .detail(
        None,
        format!("Run {name} outside of a transaction block, e.g. in a migration of its own that runs without a transaction."),
    );
    let session = ctx.session();
    Some(if assumed {
        diagnostic.note("Migration tools usually run each migration in a transaction, so we assume that the file runs in one.")
    } else if session.in_implicit_block() && !session.in_explicit_transaction() {
        diagnostic.note("The migration tool sends the statements to Postgres as one query, and Postgres runs a query with more than one statement in a transaction block. Put the statement in a section of its own.")
    } else {
        diagnostic
    })
}
