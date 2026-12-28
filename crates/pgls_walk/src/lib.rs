//! The walk over the statements of a file. Lint and the workspace's editor features (hover,
//! completions, inlay hints, semantic tokens, code actions) share it, so that they see the same
//! catalog and session at each statement.

mod file_context;
mod file_statements;
mod plpgsql;
mod statement;
mod walk;

pub use file_context::{AnalysedFileContext, CollectReferences, ResolveOptions};
pub use file_statements::{Lookahead, LookedFor};
pub use pgls_migrations::{Direction, Unit};
pub use statement::{AnalysableStatement, UnparsableStatement};
pub use walk::{
    STOP_CHECK_INTERVAL, Walk, WalkParams, WalkState, is_plain_query, transaction_mode,
    walk_statements,
};
