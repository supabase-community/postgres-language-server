//! The command that drops the cached database schemas, so that they are loaded again.

use super::{CodeAction, CodeActionKind, CommandAction, CommandActionCategory};

/// The action that invalidates the database snapshot. `disabled_reason` says why it isn't available,
/// if it isn't.
pub(crate) fn invalidate_snapshot_action(disabled_reason: Option<String>) -> CodeAction {
    CodeAction {
        title: "Invalidate Snapshot".into(),
        kind: CodeActionKind::Command(CommandAction {
            category: CommandActionCategory::InvalidateSnapshot,
        }),
        disabled_reason,
    }
}
