use crate::diagnostics::FormatDiffDiagnostic;
use crate::execute::process_file::workspace_file::WorkspaceFile;
use crate::execute::process_file::{FileResult, FileStatus, Message};
use crate::execute::walk::TraversalOptions;
use pgls_workspace::features::format::PullFileFormattingParams;
use std::path::Path;

pub(crate) fn format_file(ctx: &TraversalOptions, path: &Path) -> FileResult {
    let mut workspace_file = WorkspaceFile::new(ctx, path)?;
    format_with_guard(ctx, &mut workspace_file)
}

fn format_with_guard(ctx: &TraversalOptions, workspace_file: &mut WorkspaceFile) -> FileResult {
    let path = workspace_file.path.clone();
    let pgls_path = pgls_fs::PgLSPath::new(&path);

    let guard = workspace_file.guard();
    let format_result = guard.pull_file_formatting(PullFileFormattingParams {
        generation: None,
        project_key: guard.project_key(),
        path: pgls_path.clone(),
        range: None,
    });

    let mut format_result = format_result.map_err(Message::from)?;

    // `--skip-errors` leaves a file with syntax errors as it is.
    if ctx.config.skips(&format_result.diagnostics) {
        return Ok(ctx.skip_file(&path));
    }

    let mut diagnostics: Vec<pgls_diagnostics::Error> =
        std::mem::take(&mut format_result.diagnostics)
            .into_iter()
            .map(pgls_diagnostics::Error::from)
            .collect();

    if format_result.original == format_result.formatted && diagnostics.is_empty() {
        return Ok(FileStatus::Unchanged);
    }

    if ctx.config.allows_writes() {
        // A file with diagnostics can come back as written, e.g. with a syntax error.
        let changed = format_result.original != format_result.formatted;
        if changed {
            workspace_file.write(&format_result.formatted)?;
        }

        if !diagnostics.is_empty() {
            ctx.push_message(Message::Diagnostics {
                name: path.display().to_string(),
                content: format_result.original.clone(),
                diagnostics,
                skipped_diagnostics: 0,
            });
        }

        return Ok(if changed {
            FileStatus::Changed
        } else {
            FileStatus::Unchanged
        });
    }

    diagnostics.extend(
        FormatDiffDiagnostic::of_file(&path.display().to_string(), &format_result)
            .into_iter()
            .map(pgls_diagnostics::Error::from),
    );

    if diagnostics.is_empty() {
        Ok(FileStatus::Unchanged)
    } else {
        Ok(FileStatus::Message(Message::Diagnostics {
            name: path.display().to_string(),
            content: format_result.original,
            diagnostics,
            skipped_diagnostics: 0,
        }))
    }
}
