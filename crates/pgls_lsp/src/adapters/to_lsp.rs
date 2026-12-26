use anyhow::{Context, Result};
use pgls_line_index::{LineIndex, PositionEncoding};
use pgls_text_edit::{CompressedOp, DiffOp, TextEdit};
use pgls_text_size::{TextRange, TextSize};
use tower_lsp_server::ls_types;

/// The function is used to convert TextSize to a LSP position.
pub(crate) fn position(
    line_index: &LineIndex,
    offset: TextSize,
    position_encoding: PositionEncoding,
) -> Result<ls_types::Position> {
    let position = line_index
        .position(offset, position_encoding)
        .with_context(|| format!("could not convert offset {offset:?} into a position"))?;
    Ok(ls_types::Position::new(position.line, position.col))
}

/// The function is used to convert TextRange to a LSP range.
pub(crate) fn range(
    line_index: &LineIndex,
    range: TextRange,
    position_encoding: PositionEncoding,
) -> Result<ls_types::Range> {
    let start = position(line_index, range.start(), position_encoding)?;
    let end = position(line_index, range.end(), position_encoding)?;
    Ok(ls_types::Range::new(start, end))
}

/// The most edits that [`text_edits`] returns. Editors do work of their own for each one: in a file
/// of 64,000 lines, Neovim 0.12 with a language server takes 0.4 s to apply 2,000 edits and 7 s for
/// 46,000. The first formatting of such a file has 180,000 before they are joined.
const EDITS_MAX: usize = 2_000;

/// Convert a TextEdit diff of `old`, the text of `line_index`, to a list of LSP TextEdits.
///
/// A position can't point between the `\r` and the `\n` of a line break, so an edit that starts
/// or ends there takes in the half of the line break next to it, and keeps it, like
/// [`pgls_line_index::changed_range`].
///
/// More than [`EDITS_MAX`] edits are joined with the ones next to them, see [`join_edits`].
pub(crate) fn text_edits(
    diff: &TextEdit,
    old: &str,
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Result<Vec<ls_types::TextEdit>> {
    text_edits_up_to(EDITS_MAX, diff, old, line_index, encoding)
}

/// Like [`text_edits`], with at most `edits_max` edits.
fn text_edits_up_to(
    edits_max: usize,
    diff: &TextEdit,
    old: &str,
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Result<Vec<ls_types::TextEdit>> {
    debug_assert_eq!(
        TextSize::of(old),
        line_index.len(),
        "the line index is that of the text"
    );
    // The ranges of the old text that change and their new text, adjacent ones merged.
    let mut edits: Vec<(TextRange, String)> = Vec::new();
    let mut offset = TextSize::from(0u32);

    for op in diff.iter() {
        let (changed, new_text) = match op {
            CompressedOp::DiffOp(DiffOp::Equal { range }) => {
                offset += range.len();
                continue;
            }
            CompressedOp::DiffOp(DiffOp::Insert { range }) => {
                (TextRange::empty(offset), diff.get_text(*range))
            }
            CompressedOp::DiffOp(DiffOp::Delete { range }) => {
                let start = offset;
                offset += range.len();
                (TextRange::new(start, offset), "")
            }
            CompressedOp::EqualLines { line_count } => {
                offset += TextEdit::equal_lines_len(old, offset, *line_count)
                    .context("offset out of range while processing diff")?;
                continue;
            }
        };
        match edits.last_mut() {
            Some((last, text)) if last.end() == changed.start() => {
                *last = last.cover(changed);
                text.push_str(new_text);
            }
            _ => edits.push((changed, new_text.to_string())),
        }
    }
    debug_assert_eq!(
        offset,
        line_index.len(),
        "the diff doesn't cover the whole text"
    );
    if edits.len() > edits_max {
        let count = edits.len();
        edits = join_edits(edits, edits_max, old, line_index);
        tracing::debug!("Joined {count} edits to {}", edits.len());
    }

    edits
        .into_iter()
        .map(|(changed, mut new_text)| {
            let mut start = changed.start();
            if line_index.splits_crlf(start) {
                start -= TextSize::from(1);
                new_text.insert(0, '\r');
            }
            let mut end = changed.end();
            if line_index.splits_crlf(end) {
                end += TextSize::from(1);
                new_text.push('\n');
            }
            Ok(ls_types::TextEdit {
                range: range(line_index, TextRange::new(start, end), encoding)?,
                new_text,
            })
        })
        .collect()
}

/// Joins the edits of `old`, the text of `line_index`, that start in the same block of lines, with
/// the text between them, so that at most `edits_max` are left. The blocks have 1, 2, 4, … lines,
/// the fewest that are enough: less than twice the lines of the file divided by `edits_max`, so an
/// edit only gets long in a file that is much longer. `edits` are in order and don't overlap.
///
/// Cost: a binary search per edit, a pass over the edits for each block size, at most 32, and a
/// copy of the text between the joined ones.
fn join_edits(
    edits: Vec<(TextRange, String)>,
    edits_max: usize,
    old: &str,
    line_index: &LineIndex,
) -> Vec<(TextRange, String)> {
    let line_starts = line_index.line_starts();
    let lines: Vec<usize> = edits
        .iter()
        .map(|(range, _)| line_starts.partition_point(|start| *start <= range.start()))
        .map(|lines_up_to| lines_up_to.saturating_sub(1))
        .collect();
    // The blocks are `1 << shift` lines long.
    let blocks = |shift: u32| lines.chunk_by(move |a, b| a >> shift == b >> shift);
    let shift = (0..u32::BITS)
        .find(|shift| blocks(*shift).count() <= edits_max)
        .unwrap_or(u32::BITS - 1);

    let mut edits = edits.into_iter();
    blocks(shift)
        .filter_map(|block| {
            edits
                .by_ref()
                .take(block.len())
                .reduce(|(joined, mut text), (range, new_text)| {
                    let between = old.get(usize::from(joined.end())..usize::from(range.start()));
                    debug_assert!(between.is_some(), "the edits are in order");
                    text.push_str(between.unwrap_or_default());
                    text.push_str(&new_text);
                    (joined.cover(range), text)
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pgls_line_index::LineIndex;
    use pgls_text_edit::TextEdit;
    use tower_lsp_server::ls_types as lsp;

    use super::{text_edits, text_edits_up_to};
    use crate::adapters::from_lsp;
    use pgls_line_index::{PositionEncoding, WideEncoding};
    use pgls_text_edit::RangeEdit;
    use pgls_text_size::{TextRange, TextSize};
    use pgls_workspace::testing::{Template, TemplateFormat, psql_file};
    use proptest::prelude::*;

    /// `old` with `edits` applied like a client does, `None` unless they are in order and don't
    /// overlap.
    fn apply(
        old: &str,
        index: &LineIndex,
        encoding: PositionEncoding,
        edits: Vec<lsp::TextEdit>,
    ) -> Option<String> {
        let edits: Vec<RangeEdit> = edits
            .into_iter()
            .map(|edit| {
                let range = from_lsp::text_range(index, edit.range, encoding).unwrap();
                RangeEdit::new(range, edit.new_text)
            })
            .collect();
        RangeEdit::apply_all(old, 0u32.into(), &edits)
    }

    #[test]
    fn test_diff_1() {
        const OLD: &str = "line 1 old
line 2
line 3
line 4
line 5
line 6
line 7 old";

        const NEW: &str = "line 1 new
line 2
line 3
line 4
line 5
line 6
line 7 new";

        let line_index = LineIndex::new(OLD);
        let diff = TextEdit::from_unicode_words(OLD, NEW);

        let text_edit = text_edits(&diff, OLD, &line_index, PositionEncoding::Utf8).unwrap();

        assert_eq!(
            text_edit.as_slice(),
            &[
                lsp::TextEdit {
                    range: lsp::Range {
                        start: lsp::Position {
                            line: 0,
                            character: 7,
                        },
                        end: lsp::Position {
                            line: 0,
                            character: 10,
                        },
                    },
                    new_text: String::from("new"),
                },
                lsp::TextEdit {
                    range: lsp::Range {
                        start: lsp::Position {
                            line: 6,
                            character: 7
                        },
                        end: lsp::Position {
                            line: 6,
                            character: 10
                        }
                    },
                    new_text: String::from("new"),
                },
            ]
        );
    }

    #[test]
    fn test_diff_2() {
        const OLD: &str = "console.log(\"Variable: \" + variable);";
        const NEW: &str = "console.log(`Variable: ${variable}`);";

        let line_index = LineIndex::new(OLD);
        let diff = TextEdit::from_unicode_words(OLD, NEW);

        let text_edit = text_edits(&diff, OLD, &line_index, PositionEncoding::Utf8).unwrap();

        assert_eq!(
            text_edit.as_slice(),
            &[
                lsp::TextEdit {
                    range: lsp::Range {
                        start: lsp::Position {
                            line: 0,
                            character: 12,
                        },
                        end: lsp::Position {
                            line: 0,
                            character: 13,
                        },
                    },
                    new_text: String::from("`"),
                },
                lsp::TextEdit {
                    range: lsp::Range {
                        start: lsp::Position {
                            line: 0,
                            character: 23
                        },
                        end: lsp::Position {
                            line: 0,
                            character: 27
                        }
                    },
                    new_text: String::from("${"),
                },
                lsp::TextEdit {
                    range: lsp::Range {
                        start: lsp::Position {
                            line: 0,
                            character: 35
                        },
                        end: lsp::Position {
                            line: 0,
                            character: 35
                        }
                    },
                    new_text: String::from("}`"),
                },
            ]
        );
    }

    /// An edit that changes one half of a `\r\n` takes in the whole line break, as no position
    /// points between its halves.
    #[test]
    fn edits_keep_crlf_whole() {
        let encoding = PositionEncoding::Wide(WideEncoding::Utf16);
        for (old, new) in [
            ("select 1;\r\nselect 2;", "select 1;\nselect 2;"),
            ("select 1;\nselect 2;", "select 1;\r\nselect 2;"),
            ("select 1;\r\n", "select 1;\r\r\n"),
            ("select 1;\r\nselect 2;", "select 1;\r\n\r\nselect 2;"),
            ("select\r\n  1;\r\n", "select\n  1;\n"),
            ("select 'ä'\r\n  from t;\r\n", "select 'ä' from t;\r\n"),
        ] {
            let index = LineIndex::new(old);
            let diff = TextEdit::from_unicode_words(old, new);
            let edits: Vec<RangeEdit> = text_edits(&diff, old, &index, encoding)
                .unwrap()
                .into_iter()
                .map(|edit| {
                    let range = from_lsp::text_range(&index, edit.range, encoding).unwrap();
                    RangeEdit::new(range, edit.new_text)
                })
                .collect();
            let applied = RangeEdit::apply_all(old, 0u32.into(), &edits);
            assert_eq!(applied.as_deref(), Some(new), "{edits:?}");
        }
    }

    /// Past the limit, the edits that start in the same few lines are joined, and none covers more.
    #[test]
    fn many_edits_are_joined_with_their_neighbours() {
        const LINES: usize = super::EDITS_MAX;
        // The number of lines, and the edits and the lines of each that they lead to.
        for (lines, expected, height) in [
            (LINES / 4, LINES, 1),
            (LINES / 4 + 1, LINES / 4 + 1, 1),
            (LINES, LINES, 1),
            (LINES + 1, LINES / 2 + 1, 2),
            (LINES * 32, LINES, 32),
        ] {
            let old = "é  b  c  d\r\n".repeat(lines);
            let new = "é b c d\n".repeat(lines);
            let index = LineIndex::new(&old);
            let encoding = PositionEncoding::Wide(WideEncoding::Utf16);
            let diff = TextEdit::from_unicode_words(&old, &new);
            let edits = text_edits(&diff, &old, &index, encoding).unwrap();
            assert_eq!(edits.len(), expected, "{lines} lines");
            assert!(
                edits
                    .iter()
                    .all(|edit| edit.range.end.line - edit.range.start.line <= height)
            );
            assert!(apply(&old, &index, encoding, edits).as_deref() == Some(&new[..]));
        }
    }

    /// Lines that are joined to one don't get one edit over all of them.
    #[test]
    fn joined_edits_stay_short_when_line_breaks_go() {
        let old = "a  b\n".repeat(100);
        let new = "a b ".repeat(100);
        let index = LineIndex::new(&old);
        let diff = TextEdit::from_changed_ranges(&old, &new, []);
        let edits = text_edits_up_to(100, &diff, &old, &index, PositionEncoding::Utf8).unwrap();
        assert_eq!(edits.len(), 100);
        assert!(
            edits
                .iter()
                .all(|edit| edit.range.end.line - edit.range.start.line <= 1)
        );
        assert_eq!(
            apply(&old, &index, PositionEncoding::Utf8, edits).as_deref(),
            Some(&new[..])
        );
    }

    /// The diff collapses the lines of a long unchanged stretch, which end at `\n` only. A lone
    /// `\r` in them, which ends a line of the LSP, doesn't change where the stretch ends.
    #[test]
    fn edits_after_unchanged_lines_with_a_lone_cr() {
        let old = "select  1;\nselect 2;\nselect 3;\nselect 4;\nselect 5;\rselect 6;\nselect 7;\nselect 8;\nselect 9;\nselect  10;\n";
        let new = old.replace("  ", " ");
        let index = LineIndex::new(old);
        let diff = TextEdit::from_unicode_words(old, &new);
        let encoding = PositionEncoding::Utf8;
        let edits: Vec<RangeEdit> = text_edits(&diff, old, &index, encoding)
            .unwrap()
            .into_iter()
            .map(|edit| {
                let range = from_lsp::text_range(&index, edit.range, encoding).unwrap();
                RangeEdit::new(range, edit.new_text)
            })
            .collect();
        let applied = RangeEdit::apply_all(old, 0u32.into(), &edits);
        assert_eq!(applied.as_deref(), Some(new.as_str()), "{edits:?}");
    }

    /// The edits of a formatting, which changes the whitespace and the case of the keywords,
    /// turn the document into the formatted text, also with non-ASCII text and `\r\n`.
    #[test]
    fn formatting_edits_apply_to_the_formatted_text() {
        let old = "SELECT a,  'ä😀' FROM t WHERE a = 1 AND b = 2;\r\n\r\n\r\nINSERT INTO t(a) VALUES (1),(2);\r\nselect\u{a0}1;";
        let new = "select\n  a,\n  'ä😀'\nfrom\n  t\nwhere\n  a = 1 and\n  b = 2;\n\ninsert into t (a)\nvalues\n  (1),\n  (2);\n\nselect 1;\n";
        for encoding in [
            PositionEncoding::Utf8,
            PositionEncoding::Wide(WideEncoding::Utf16),
        ] {
            for (old, new) in [(old, new), (new, old)] {
                let index = LineIndex::new(old);
                let diff = TextEdit::from_unicode_words(old, new);
                let edits: Vec<RangeEdit> = text_edits(&diff, old, &index, encoding)
                    .unwrap()
                    .into_iter()
                    .map(|edit| {
                        let range = from_lsp::text_range(&index, edit.range, encoding).unwrap();
                        RangeEdit::new(range, edit.new_text)
                    })
                    .collect();
                let applied = RangeEdit::apply_all(old, 0u32.into(), &edits);
                assert_eq!(applied.as_deref(), Some(new), "{edits:?}");
            }
        }
    }

    /// Applied, the edits of a formatting are the text that the CLI writes, for random files of
    /// COPY data, statements and comments, whole and in a range.
    #[test]
    fn formatting_edits_of_random_files_apply_to_the_text_of_the_cli() {
        let format = TemplateFormat::new(Template::None);
        proptest!(|(
            parts in prop::collection::vec(any::<u64>(), 1..=7),
            range in any::<Option<(prop::sample::Index, prop::sample::Index)>>(),
            utf8 in any::<bool>(),
            edits_max in 1usize..=20,
        )| {
            let file = psql_file(&parts).text;
            let index = LineIndex::new(&file);
            let encoding = if utf8 {
                PositionEncoding::Utf8
            } else {
                PositionEncoding::Wide(WideEncoding::Utf16)
            };
            let offset = |at: prop::sample::Index| {
                TextSize::try_from(file.floor_char_boundary(at.index(file.len() + 1))).unwrap()
            };
            let range = range.map(|(from, to)| {
                let (from, to) = (offset(from), offset(to));
                TextRange::new(from.min(to), from.max(to))
            });
            let formatted = format.format(&file, range);
            let diff = TextEdit::from_unicode_words(&file, &formatted);
            let edits = text_edits(&diff, &file, &index, encoding).unwrap();
            let applied = apply(&file, &index, encoding, edits);
            prop_assert_eq!(applied.as_deref(), Some(&formatted[..]), "{:?}", file);
            // The same with the edits joined.
            let edits = text_edits_up_to(edits_max, &diff, &file, &index, encoding).unwrap();
            prop_assert!(edits.len() <= edits_max);
            let applied = apply(&file, &index, encoding, edits);
            prop_assert_eq!(applied.as_deref(), Some(&formatted[..]), "{:?}", file);
        });
    }
}
