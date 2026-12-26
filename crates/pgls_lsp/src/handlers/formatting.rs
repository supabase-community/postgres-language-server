use pgls_line_index::{LineIndex, PositionEncoding};
use pgls_text_edit::{RangeEdit, TextEdit as PglsTextEdit};
use pgls_workspace::features::format::{
    PullFileFormattingParams, PullFormattingResult, StatementFormatResult,
};
use tower_lsp_server::ls_types::{
    DocumentFormattingParams, DocumentRangeFormattingParams, TextEdit,
};

use crate::{
    adapters::{from_lsp, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The formatted document.
pub(crate) fn pull_formatting(
    session: &Session,
    doc: &Document,
    params: DocumentFormattingParams,
) -> Result<PullFormattingResult, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    Ok(session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: None,
            generation: doc.generation,
        })?)
}

/// The document with the statements in the range of `params` formatted.
pub(crate) fn pull_range_formatting(
    session: &Session,
    doc: &Document,
    params: DocumentRangeFormattingParams,
) -> Result<PullFormattingResult, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);
    let range = from_lsp::text_range(&doc.line_index, params.range, session.position_encoding())?;

    Ok(session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: Some(range),
            generation: doc.generation,
        })?)
}

/// The edits that turn the document into the formatted text of `result`, whose original text is
/// the document's.
pub(crate) fn formatting(
    session: &Session,
    doc: &Document,
    result: PullFormattingResult,
) -> Result<Option<Vec<TextEdit>>, LspError> {
    if result.original == result.formatted {
        return Ok(None);
    }

    let edits = edits(&result, &doc.line_index, session.position_encoding())?;
    Ok(Some(edits))
}

/// The largest file whose words are aligned as a whole, whatever its statements are. That is
/// cheap for a small file, about 10 ms for 100 queries with two casts each, and may find a match
/// that is a few bytes shorter than those of the statements on their own.
const WHOLE_DIFF_BYTES_MAX: usize = 8 * 1024;

/// The edits that turn the original text of `result`, the text of `line_index`, into the formatted
/// text. They are in order and don't overlap.
///
/// Cost: O(text), and the diff of each changed statement on its own, see
/// [`PglsTextEdit::from_changed_ranges`].
fn edits(
    result: &PullFormattingResult,
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Result<Vec<TextEdit>, LspError> {
    let changed = if result.original.len() <= WHOLE_DIFF_BYTES_MAX {
        &[]
    } else {
        result.statements.as_slice()
    };
    edits_of_statements(result, changed, line_index, encoding)
}

/// Like [`edits`], with the words of each of `changed`, statements of `result`, aligned on their
/// own.
fn edits_of_statements(
    result: &PullFormattingResult,
    changed: &[StatementFormatResult],
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Result<Vec<TextEdit>, LspError> {
    let diff = PglsTextEdit::from_changed_ranges(
        &result.original,
        &result.formatted,
        changed
            .iter()
            .map(|statement| (statement.range, statement.formatted_range)),
    );
    let edits = to_lsp::text_edits(&diff, &result.original, line_index, encoding)?;
    debug_assert_eq!(
        apply(&result.original, line_index, encoding, &edits).as_ref(),
        Some(&result.formatted),
        "the edits don't format the document"
    );
    Ok(edits)
}

/// `text`, the text of `line_index`, with `edits` applied like a client does. `None` unless they
/// are in order and don't overlap.
fn apply(
    text: &str,
    line_index: &LineIndex,
    encoding: PositionEncoding,
    edits: &[TextEdit],
) -> Option<String> {
    let edits: Vec<RangeEdit> = edits
        .iter()
        .map(|edit| {
            let range = from_lsp::text_range(line_index, edit.range, encoding).ok()?;
            Some(RangeEdit::new(range, edit.new_text.clone()))
        })
        .collect::<Option<_>>()?;
    RangeEdit::apply_all(text, 0.into(), &edits)
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use pgls_fs::PgLSPath;
    use pgls_line_index::WideEncoding;
    use pgls_text_size::{TextRange, TextSize};
    use pgls_workspace::{
        Workspace,
        workspace::{
            OpenFileParams, RegisterProjectFolderParams, UpdateSettingsParams,
            server::WorkspaceServer,
        },
    };
    use proptest::prelude::*;

    use super::*;

    const ENCODINGS: [PositionEncoding; 3] = [
        PositionEncoding::Utf8,
        PositionEncoding::Wide(WideEncoding::Utf16),
        PositionEncoding::Wide(WideEncoding::Utf32),
    ];

    /// `text` formatted with `settings`, the members of the configuration.
    fn format(text: &str, range: Option<TextRange>, settings: &str) -> PullFormattingResult {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration: serde_json::from_str(&format!(
                    r#"{{ "db": {{ "disableConnection": true }}{settings} }}"#
                ))
                .unwrap(),
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            })
            .unwrap();
        let path = PgLSPath::new("test.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: text.to_string(),
                version: 1,
            })
            .unwrap();
        workspace
            .pull_file_formatting(PullFileFormattingParams {
                project_key,
                path,
                range,
                generation: None,
            })
            .unwrap()
    }

    /// The edits of `result` give the formatted text with every encoding, and are in order and
    /// apart from each other.
    fn check(result: &PullFormattingResult) -> Result<(), TestCaseError> {
        for statement in &result.statements {
            prop_assert_eq!(&result.original[statement.range], &statement.original);
            prop_assert_eq!(
                &result.formatted[statement.formatted_range],
                &statement.formatted
            );
        }
        let line_index = LineIndex::new(&result.original);
        for encoding in ENCODINGS {
            for changed in [&[], result.statements.as_slice()] {
                let edits = edits_of_statements(result, changed, &line_index, encoding).unwrap();
                for (edit, next) in edits.iter().zip(edits.iter().skip(1)) {
                    prop_assert!(edit.range.end <= next.range.start, "{edit:?} {next:?}");
                }
                let applied = apply(&result.original, &line_index, encoding, &edits);
                prop_assert_eq!(applied.as_ref(), Some(&result.formatted));
            }
        }
        Ok(())
    }

    /// Only the words of a statement count for its diff: one alignment of the whole file reached
    /// its time limit here, which replaced thousands of lines with one edit. The edits of up to four
    /// lines are joined, see `to_lsp::text_edits`.
    #[test]
    fn the_edits_of_a_file_with_many_casts_stay_short() {
        let text: String = (0..1_600)
            .map(|i| format!("SELECT a.id::bigint, a.name_{i}\nFROM t a\nWHERE a.b > 'x'::date;\n"))
            .collect();
        let result = format(&text, None, "");
        let edits = edits(&result, &LineIndex::new(&text), PositionEncoding::Utf8).unwrap();
        assert!((1_000..=2_000).contains(&edits.len()), "{}", edits.len());
        let lines = edits
            .iter()
            .map(|edit| edit.range.end.line - edit.range.start.line)
            .max();
        assert!(lines <= Some(4), "{lines:?}");
    }

    const PARTS: &[&str] = &[
        "SELECT  a::int, b::text FROM t WHERE a = 1::bigint;",
        "select 1;",
        "SELECT 'ä😀',  \"é\"::text /* 日本 */ FROM t;",
        "selct 1;",
        "select 1",
        "SELECT  1 \\gexec",
        "copy t from stdin;\n1\n\n\nä\n\\.",
        "copy t from stdin;",
        "SELECT  %s::int, '%d';",
        "SELECT  {}::int;",
        "SELECT  ${A}::int;",
        "-- +goose ENVSUB ON",
        "-- 😀 a comment",
        "/* a\n\n\n\n comment */",
        "create function f() returns int language sql as $$SELECT  1::int$$;",
        "create function g() returns void language plpgsql as $$BEGIN perform  1::int; END$$;",
        "",
    ];

    const SETTINGS: &[&str] = &[
        "",
        r#", "format": { "castStyle": "operator", "keywordCase": "upper" }"#,
        r#", "format": { "lineWidth": 20, "commaStyle": "leading" }"#,
        r#", "format": { "layout": "expanded", "indentStyle": "tabs" }"#,
        r#", "templating": { "syntax": "go-printf" }"#,
        r#", "templating": { "syntax": "rust-fmt" }"#,
        r#", "migrations": { "tool": "goose" }"#,
    ];

    /// The statements of the regression tests of the newest Postgres, up to 4 KB each.
    static REGRESSION: LazyLock<Vec<String>> = LazyLock::new(|| {
        pgls_postgres_regress::versions()
            .last()
            .unwrap()
            .upstream_files()
            .iter()
            .flat_map(|(_, text)| {
                pgls_statement_splitter::split(text)
                    .ranges
                    .into_iter()
                    .map(|range| text[range].to_string())
            })
            .filter(|statement| statement.len() <= 4 * 1024)
            .collect()
    });

    fn part() -> impl Strategy<Value = String> {
        let text = prop_oneof![
            prop::sample::select(PARTS).prop_map(String::from),
            any::<prop::sample::Index>().prop_map(|index| index.get(&REGRESSION).clone()),
        ];
        let separator = prop::sample::select(vec!["\n", " ", "", "\n\n\n\n", " \n\t\n", "\r\r\n"]);
        (text, separator).prop_map(|(text, separator)| text + separator)
    }

    proptest! {
        /// The edits give the formatted text, for whole files and ranges, with the line breaks of
        /// Windows and non-ASCII text.
        #[test]
        fn edits_apply_to_the_formatted_text(
            parts in prop::collection::vec(part(), 0..10),
            crlf in any::<bool>(),
            settings in prop::sample::select(SETTINGS),
            range in prop::option::of((any::<prop::sample::Index>(), any::<prop::sample::Index>())),
        ) {
            let mut text = parts.concat();
            if crlf {
                text = text.replace('\n', "\r\n");
            }
            let range = range.map(|(a, b)| {
                let offset = |index: prop::sample::Index| {
                    TextSize::try_from(index.index(text.len() + 1)).unwrap()
                };
                TextRange::new(offset(a).min(offset(b)), offset(a).max(offset(b)))
            });
            let result = format(&text, range, settings);
            check(&result)?;
        }
    }
}
