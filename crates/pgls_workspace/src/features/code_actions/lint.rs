//! The lint code actions: the fixes of the lint diagnostics, the actions that suppress them, and
//! applying all fixes of a file.

use std::borrow::Cow;

use pgls_analyse::Applicability;
use pgls_analyser::{LinterDiagnostic, RuleFix};
use pgls_configuration::RuleSelector;
use pgls_diagnostics::Diagnostic;
use pgls_fs::PgLSPath;
use pgls_line_index::{LineBreak, Lines};
use pgls_text_size::{TextRange, TextSize};
use tracing::warn;

use super::{
    ActionCategory, CodeAction, CodeActionKind, EditAction, RangeEdit, SUPPRESSION_ACTION_CATEGORY,
};
use crate::workspace::{Document, DocumentSettings, Generations};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FixFileParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    pub fix_file_mode: FixFileMode,
    pub only: Vec<RuleSelector>,
    pub skip: Vec<RuleSelector>,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

/// Which fixes `fix_file` applies.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FixFileMode {
    /// Only the fixes that are safe to apply.
    SafeFixes,
    /// The safe and the unsafe fixes.
    SafeAndUnsafeFixes,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FixFileResult {
    /// The content of the file with the fixes applied.
    pub code: String,
    /// The number of fixes that were applied.
    pub fixes_applied: u32,
    /// The number of unsafe fixes that were not applied with [FixFileMode::SafeFixes].
    pub skipped_suggested_fixes: u32,
}

/// The fixes of the lint diagnostics at `cursor`, and an action to suppress each of them.
/// `diagnostics` are the lint diagnostics of `doc` that are not suppressed.
pub(crate) fn lint_actions<'a>(
    diagnostics: impl IntoIterator<Item = &'a LinterDiagnostic>,
    doc: &Document,
    cursor: TextSize,
) -> Vec<CodeAction> {
    let mut actions = Vec::new();
    for diagnostic in diagnostics {
        let Some(span) = diagnostic.location().span else {
            continue;
        };
        if !span.contains_inclusive(cursor) {
            continue;
        }
        let category = diagnostic.get_category_name();
        let rule = category.strip_prefix("lint/").unwrap_or(category);

        // A fix must not write the placeholder of an `ENVSUB` expansion into the file, and must
        // keep the SQL valid.
        if let Some(fix) = diagnostic.get_fix().filter(|fix| {
            !fix.edits()
                .iter()
                .any(|edit| doc.touches_placeholder(edit.range))
                && fix.keeps_sql_valid(doc.text(), doc.statement_ranges())
        }) {
            actions.push(CodeAction {
                title: fix.message.clone(),
                kind: CodeActionKind::Edit(EditAction {
                    rule: Some(category.to_string()),
                    category: ActionCategory::QuickFix(Cow::Owned(rule.to_string())),
                    applicability: fix.applicability,
                    edits: fix.edits().to_vec(),
                }),
                disabled_reason: None,
            });
        }

        actions.push(CodeAction {
            title: format!("Suppress rule {rule} for this statement"),
            kind: CodeActionKind::Edit(EditAction {
                rule: Some(category.to_string()),
                category: ActionCategory::Other(Cow::Borrowed(SUPPRESSION_ACTION_CATEGORY)),
                applicability: Applicability::MaybeIncorrect,
                edits: vec![suppression_edit(doc, span.start(), rule)],
            }),
            disabled_reason: None,
        });
    }
    actions
}

/// Applies the fixes of the lint diagnostics to `code`, the content of the file at `path`, until
/// no fix is left. `open` is the open document of the file, whose migration tool the
/// intermediate document keeps. `lint` returns the lint diagnostics of a document that are not
/// suppressed.
///
/// Cost: a split and a parse of every statement for the first pass. Each further pass applies
/// its fixes to the same document, which splits and parses only the statements around them.
pub(crate) fn fix_file(
    path: &PgLSPath,
    open: &Document,
    code: String,
    mode: FixFileMode,
    mut lint: impl FnMut(&Document) -> Vec<LinterDiagnostic>,
) -> FixFileResult {
    /// Fixes can enable other fixes, e.g. `CONCURRENTLY` enables `IF NOT EXISTS`, and fixes
    /// that overlap are applied one after the other.
    const MAX_PASSES: usize = 10;

    let mut fixes_applied = 0;
    let mut skipped_suggested_fixes = 0;
    let mut converged = false;
    // The first pass lints the open document, whose cache keeps the analysis of its content for
    // the diagnostics that usually follow, like those `check --fix` pulls when nothing was fixed.
    // The later passes lint a copy: the open document shares its cache with its clones, and
    // changing it would drop what the cache keeps for the open content.
    let mut generations = Generations::default();
    let mut fixed: Option<Document> = None;
    for pass in 1..=MAX_PASSES {
        let doc = fixed.as_ref().unwrap_or(open);
        let diagnostics = lint(doc);

        skipped_suggested_fixes = 0;
        let mut fixes: Vec<&RuleFix> = Vec::new();
        for fix in diagnostics
            .iter()
            .filter_map(LinterDiagnostic::get_fix)
            .filter(|fix| {
                !fix.edits()
                    .iter()
                    .any(|edit| doc.touches_placeholder(edit.range))
                    && fix.keeps_sql_valid(doc.text(), doc.statement_ranges())
            })
        {
            if fix.applicability == Applicability::Always || mode == FixFileMode::SafeAndUnsafeFixes
            {
                fixes.push(fix);
            } else {
                skipped_suggested_fixes += 1;
            }
        }
        fixes.sort_by_key(|fix| fix.range().map(TextRange::start));

        // Applies the fixes that don't touch the text of an earlier fix in this pass.
        let mut edits: Vec<RangeEdit> = Vec::new();
        let mut applied = 0;
        for fix in fixes {
            let Some(range) = fix.range() else {
                continue;
            };
            if edits
                .last()
                .is_some_and(|previous| range.start() <= previous.range.end())
            {
                continue;
            }
            edits.extend_from_slice(fix.edits());
            applied += 1;
        }
        if applied == 0 {
            converged = true;
            break;
        }
        let Some(code) = RangeEdit::apply_all(doc.get_document_content(), 0.into(), &edits) else {
            warn!(
                ?path,
                "The edits of the fixes don't fit the file, none applied"
            );
            break;
        };
        fixes_applied += applied;
        // `pass` is at most `MAX_PASSES`.
        let version = i32::try_from(pass).unwrap_or(i32::MAX);
        match &mut fixed {
            Some(fixed) => fixed
                .update_content(code, version, &mut generations)
                .drop_in_background(),
            None => {
                fixed = Some(Document::open(
                    DocumentSettings {
                        project_key: open.project_key(),
                        settings_version: open.settings_version(),
                        migration_tool: open.migration_tool(),
                        template: open.template(),
                        max_size: open.max_size(),
                    },
                    code,
                    version,
                    &mut generations,
                ));
            }
        }
    }
    if !converged {
        warn!(
            ?path,
            "Fixes still changed the file after {MAX_PASSES} passes, some may be left"
        );
    }

    FixFileResult {
        code: fixed.map_or(code, |fixed| fixed.get_document_content().to_owned()),
        fixes_applied,
        skipped_suggested_fixes,
    }
}

/// The edit that adds `-- pgls-ignore <rule>` on its own line above the statement at `offset`,
/// with the statement's indentation and the file's line ending. Above the statement, the comment
/// suppresses the rule for all of the statement, including the bodies of its functions.
fn suppression_edit(doc: &Document, offset: TextSize, rule: &str) -> RangeEdit {
    let content = doc.get_document_content();
    let start = doc
        .statement_ranges()
        .iter()
        .find(|statement| statement.contains_inclusive(offset))
        .map_or(offset, |statement| statement.start());
    let line_ending = LineBreak::first_in(content)
        .unwrap_or(LineBreak::Lf)
        .as_str();

    let line_start = Lines::new(content).line_at(start).start();
    let before = &content[usize::from(line_start)..usize::from(start)];
    let indentation: String = before
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    if before.trim().is_empty() {
        RangeEdit {
            range: TextRange::empty(start - TextSize::of(before)),
            new_text: format!("{indentation}-- pgls-ignore {rule}{line_ending}"),
        }
    } else {
        // The statement starts after another one on the same line, so it moves to a line of its
        // own.
        let previous_end = start - (TextSize::of(before) - TextSize::of(before.trim_end()));
        RangeEdit {
            range: TextRange::new(previous_end, start),
            new_text: format!(
                "{line_ending}{indentation}-- pgls-ignore {rule}{line_ending}{indentation}"
            ),
        }
    }
}
