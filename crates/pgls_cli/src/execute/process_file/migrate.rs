use crate::diagnostics::MigrateDiagnostic;
use crate::execute::diagnostics::ResultIoExt;
use crate::execute::process_file::{FileResult, FileStatus, Message};
use crate::execute::walk::TraversalOptions;
use pgls_diagnostics::Error;
use pgls_fs::OpenOptions;
use pgls_suppressions::legacy::LegacySuppression;
use pgls_text_edit::RangeEdit;
use pgls_text_size::TextSize;
use std::path::Path;

/// Rewrites the suppression comments of the file in the forms that 1.0 removed, or reports the
/// change without `--write`. Reports the `plpgsql_check` suppressions, which it can't rewrite.
pub(crate) fn migrate_file(ctx: &TraversalOptions, path: &Path) -> FileResult {
    let name = path.display().to_string();
    let open_options = OpenOptions::default()
        .read(true)
        .write(ctx.config.allows_writes());
    let mut file = ctx
        .fs
        .open_with_options(path, open_options)
        .with_file_path(name.clone())?;
    let mut content = String::new();
    file.read_to_string(&mut content)
        .with_file_path(name.clone())?;

    let mut edits = Vec::new();
    let mut diagnostics = Vec::new();
    for suppression in LegacySuppression::find_all(&content) {
        match suppression {
            LegacySuppression::Rewrite(edit) => edits.push(edit),
            LegacySuppression::PlpgsqlCheck(range) => {
                diagnostics.push(Error::from(MigrateDiagnostic {
                    span: Some(range),
                    ..MigrateDiagnostic::manual(
                        Some(&name),
                        "`plpgsql_check` was removed in 1.0, and only you know which rule \
                         replaces it here. Suppress the rule that reports the finding instead, \
                         like `-- pgls-ignore noUnusedVariables`.",
                    )
                }));
            }
        }
    }
    // The edits come in order and don't overlap, see `LegacySuppression::find_all`.
    let migrated = RangeEdit::apply_all(&content, TextSize::from(0), &edits)
        .unwrap_or_else(|| content.clone());

    let changed = migrated != content;
    if changed {
        if ctx.config.allows_writes() {
            file.set_content(migrated.as_bytes())
                .with_file_path(name.clone())?;
        } else {
            diagnostics.push(Error::from(MigrateDiagnostic::diff(
                &name,
                "Suppression comments could be migrated using `--write`",
                &content,
                &migrated,
            )));
        }
    }

    let status = if changed && ctx.config.allows_writes() {
        FileStatus::Changed
    } else {
        FileStatus::Unchanged
    };
    if diagnostics.is_empty() {
        return Ok(status);
    }
    let message = Message::Diagnostics {
        name,
        content,
        diagnostics,
        skipped_diagnostics: 0,
    };
    if matches!(status, FileStatus::Changed) {
        ctx.push_message(message);
        return Ok(status);
    }
    Ok(FileStatus::Message(message))
}
