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

/// Convert a TextEdit diff of `old`, the text of `line_index`, to a list of LSP TextEdits.
///
/// A position can't point between the `\r` and the `\n` of a line break, so an edit that starts
/// or ends there takes in the half of the line break next to it, and keeps it, like
/// [`pgls_line_index::changed_range`].
///
/// More than `edits_max` edits are joined with the ones next to them, see [`join_edits`].
pub(crate) fn text_edits(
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
    let mut edits = changed_ranges(diff, old, line_index)?;
    if edits.len() > edits_max {
        let count = edits.len();
        let touch = count > VS_CODE_EDITS_MAX && old.chars().nth(VS_CODE_DIFF_CHARS_MAX).is_some();
        edits = join_edits(edits, edits_max, touch, old, line_index);
        tracing::debug!("Joined {count} edits to {}", edits.len());
    }
    to_text_edits(edits, line_index, encoding)
}

/// The LSP TextEdits of `edits`, ranges of the text of `line_index` and their new text.
fn to_text_edits(
    edits: Vec<(TextRange, String)>,
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Result<Vec<ls_types::TextEdit>> {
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

/// The ranges of `old`, the text of `line_index`, that `diff` changes and their new text, in order
/// and adjacent ones merged.
fn changed_ranges(
    diff: &TextEdit,
    old: &str,
    line_index: &LineIndex,
) -> Result<Vec<(TextRange, String)>> {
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
    Ok(edits)
}

/// VS Code applies more edits than this as one.
const VS_CODE_EDITS_MAX: usize = 1_000;

/// The longest edit that VS Code compares with the text it replaces, in characters. It waits up to a
/// second for that, and its worker goes on after it: 25 s for 250 edits of 12,000 characters.
const VS_CODE_DIFF_CHARS_MAX: usize = 100_000;

/// Joins the edits of `old`, the text of `line_index`, that start in the same block of lines, with
/// the text between them, so that at most `edits_max` are left. The blocks have 1, 2, 4, … lines,
/// the fewest that are enough: less than twice the lines of the file divided by `edits_max`, so an
/// edit only gets long in a file that is much longer. `edits` are in order and don't overlap.
///
/// With `touch`, an edit replaces its whole block, so that the edits of neighbouring blocks touch.
/// VS Code merges those, and doesn't compare the merged one if it is longer than
/// [`VS_CODE_DIFF_CHARS_MAX`]. That is for more than [`VS_CODE_EDITS_MAX`] edits, which VS Code
/// would make one anyway. Every client gets the same edits, whatever its name: Neovim applies
/// touching ones like any others.
///
/// Cost: a binary search per edit, a pass over the edits for each block size, at most 32, and a
/// copy of the text between the joined ones.
fn join_edits(
    edits: Vec<(TextRange, String)>,
    edits_max: usize,
    touch: bool,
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

    let block_lines = 1usize << shift;
    let line_start = |line: usize| line_starts.get(line).copied().unwrap_or(line_index.len());
    let mut edits = edits.into_iter();
    let mut last_end = TextSize::from(0);
    blocks(shift)
        .filter_map(|block| {
            let (range, text) = edits.by_ref().take(block.len()).reduce(
                |(joined, mut text), (range, new_text)| {
                    let between = old.get(usize::from(joined.end())..usize::from(range.start()));
                    debug_assert!(between.is_some(), "the edits are in order");
                    text.push_str(between.unwrap_or_default());
                    text.push_str(&new_text);
                    (joined.cover(range), text)
                },
            )?;
            if !touch {
                return Some((range, text));
            }
            // An edit can reach into the next blocks, whose edit then starts at its end.
            let first_line = block.first().map_or(0, |line| line - line % block_lines);
            let start = line_start(first_line).max(last_end).min(range.start());
            let mut end = line_start(first_line + block_lines).max(range.end());
            // Not between a `\r` and its `\n`, which this edit and the next would both take in.
            if line_index.splits_crlf(end) {
                end += TextSize::from(1);
            }
            last_end = end;
            let before = old.get(usize::from(start)..usize::from(range.start()))?;
            let after = old.get(usize::from(range.end())..usize::from(end))?;
            Some((TextRange::new(start, end), [before, &text, after].concat()))
        })
        .collect()
}

/// The edits of `diff` joined to at most `edits_max`, touching or not whatever the size of `old`.
#[cfg(test)]
pub(crate) fn joined_text_edits(
    edits_max: usize,
    touch: bool,
    diff: &TextEdit,
    old: &str,
    line_index: &LineIndex,
    encoding: PositionEncoding,
) -> Vec<ls_types::TextEdit> {
    let edits = changed_ranges(diff, old, line_index).unwrap();
    let edits = join_edits(edits, edits_max, touch, old, line_index);
    to_text_edits(edits, line_index, encoding).unwrap()
}

#[cfg(test)]
mod tests {
    use pgls_line_index::LineIndex;
    use pgls_text_edit::TextEdit;
    use tower_lsp_server::ls_types as lsp;

    use super::{joined_text_edits, text_edits};

    /// A limit that a formatting has, see `handlers::formatting::edits_max`.
    const EDITS_MAX: usize = 1_000;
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

        let text_edit =
            text_edits(EDITS_MAX, &diff, OLD, &line_index, PositionEncoding::Utf8).unwrap();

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

        let text_edit =
            text_edits(EDITS_MAX, &diff, OLD, &line_index, PositionEncoding::Utf8).unwrap();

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
            let edits: Vec<RangeEdit> = text_edits(EDITS_MAX, &diff, old, &index, encoding)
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
        const LINES: usize = EDITS_MAX;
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
            let edits = text_edits(EDITS_MAX, &diff, &old, &index, encoding).unwrap();
            assert_eq!(edits.len(), expected, "{lines} lines");
            assert!(
                edits
                    .iter()
                    .all(|edit| edit.range.end.line - edit.range.start.line <= height)
            );
            assert!(apply(&old, &index, encoding, edits).as_deref() == Some(&new[..]));
        }
    }

    /// The edits of neighbouring blocks touch in a file that VS Code would compare for too long.
    #[test]
    fn joined_edits_touch_in_a_long_file() {
        for (lines, touch, line) in [
            (10_000, false, "a  b\n"),
            (40_000, true, "a  b\n"),
            (40_000, true, "a  b\r\n"),
        ] {
            let old = line.repeat(lines);
            let new = "a b\n".repeat(lines);
            let index = LineIndex::new(&old);
            let diff = TextEdit::from_unicode_words(&old, &new);
            let edits = text_edits(100, &diff, &old, &index, PositionEncoding::Utf8).unwrap();
            assert!(edits.len() <= 100);
            let touching = edits
                .windows(2)
                .filter(|pair| pair[0].range.end == pair[1].range.start);
            assert_eq!(touching.count(), if touch { edits.len() - 1 } else { 0 });
            assert!(
                apply(&old, &index, PositionEncoding::Utf8, edits).as_deref() == Some(&new[..])
            );
        }
    }

    /// Lines that are joined to one don't get one edit over all of them.
    #[test]
    fn joined_edits_stay_short_when_line_breaks_go() {
        let old = "a  b\n".repeat(100);
        let new = "a b ".repeat(100);
        let index = LineIndex::new(&old);
        let diff = TextEdit::from_changed_ranges(&old, &new, []);
        let edits = text_edits(100, &diff, &old, &index, PositionEncoding::Utf8).unwrap();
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
        let edits: Vec<RangeEdit> = text_edits(EDITS_MAX, &diff, old, &index, encoding)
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
                let edits: Vec<RangeEdit> = text_edits(EDITS_MAX, &diff, old, &index, encoding)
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
            crlf in any::<bool>(),
        )| {
            let mut file = psql_file(&parts).text;
            if crlf {
                file = file.replace("\r\n", "\n").replace('\n', "\r\n");
            }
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
            let edits = text_edits(EDITS_MAX, &diff, &file, &index, encoding).unwrap();
            let applied = apply(&file, &index, encoding, edits);
            prop_assert_eq!(applied.as_deref(), Some(&formatted[..]), "{:?}", file);
            // The same with the edits joined.
            let edits = text_edits(edits_max, &diff, &file, &index, encoding).unwrap();
            prop_assert!(edits.len() <= edits_max);
            let applied = apply(&file, &index, encoding, edits);
            prop_assert_eq!(applied.as_deref(), Some(&formatted[..]), "{:?}", file);
            for touch in [false, true] {
                let edits = joined_text_edits(edits_max, touch, &diff, &file, &index, encoding);
                prop_assert!(edits.len() <= edits_max);
                let applied = apply(&file, &index, encoding, edits);
                prop_assert_eq!(applied.as_deref(), Some(&formatted[..]), "{:?}", file);
            }
        });
    }
}
