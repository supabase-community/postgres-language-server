//! The diff of [`TextEditBuilder::with_unicode_words_diff`].
//!
//! The texts diffed here are mostly a statement and its formatted text, which differ in the
//! whitespace between the words and the case of the keywords. A diff of all the Unicode words,
//! whitespace included, takes Myers' algorithm O((N + M) · D) steps with D the number of words
//! that differ, which is quadratic when the formatter breaks every line: 4.4 s on a `WHERE` of
//! 16,000 `AND`s. So the words are aligned without their whitespace and their case, which a
//! formatter keeps, and the whitespace and case are compared word by word afterwards. Only the
//! words that the alignment can't match cost more than linear time.
//!
//! The diff of a formatted file is made of the diffs of its changed statements and of the text
//! between them, since a word that the formatter rewrites, like the cast `x::int` to
//! `cast(x as int)`, adds to D: over 1,600 queries with two casts each, one alignment of the whole
//! file reached [`ALIGNMENT_DURATION_MAX`]. The lines that two texts start and end with alike
//! aren't split into words.
//!
//! Cost: O(text) to compare the equal lines, O(N + M) to split the rest into words, plus O((N + M) · D) for Myers' algorithm, with N and M the
//! number of words of a pair that aren't whitespace and D the number of them that differ ignoring ASCII
//! case. Between 28,400 statements and their formatted text, D is about 0 and the diff takes
//! 61 ms in a release build.

use std::{
    cmp::Ordering,
    hash::{Hash, Hasher},
    ops::Range,
};

use pgls_text_size::TextRange;
use similar::{Algorithm, DiffOp};
use unicode_segmentation::UnicodeSegmentation;

use crate::TextEditBuilder;

/// How long Myers' algorithm may align the words of the two texts, of all their pairs together. When it's hit, the rest of
/// the alignment is a coarse delete and insert, which is still a correct diff. This only bounds
/// texts that differ in most of their words: the formatting of 28,400 statements aligns in
/// 61 ms. Not on WebAssembly, where `Instant::now` panics: there the alignment has no bound.
#[cfg(not(target_arch = "wasm32"))]
const ALIGNMENT_DURATION_MAX: std::time::Duration = std::time::Duration::from_millis(500);

/// A word of a text that isn't whitespace, as byte ranges of the text.
struct Word {
    /// The whitespace before the word.
    gap: Range<usize>,
    text: Range<usize>,
}

/// The text of a word, compared ignoring ASCII case to align the words of the two texts.
struct Key<'a>(&'a str);

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}

impl Eq for Key<'_> {}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for byte in self.0.bytes() {
            state.write_u8(byte.to_ascii_lowercase());
        }
        state.write_usize(self.0.len());
    }
}

impl PartialOrd for Key<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let lower = |key: &Self| {
            key.0
                .bytes()
                .map(|byte| byte.to_ascii_lowercase())
                .collect::<Vec<_>>()
        };
        lower(self).cmp(&lower(other))
    }
}

/// The words of `text` in `range` that aren't whitespace, and the whitespace after the last one.
fn words(text: &str, range: Range<usize>) -> (Vec<Word>, Range<usize>) {
    let mut words = Vec::new();
    let mut gap_start = range.start;
    for (offset, segment) in slice(text, range.clone()).split_word_bound_indices() {
        if segment.chars().all(char::is_whitespace) {
            continue;
        }
        let start = range.start + offset;
        let end = start + segment.len();
        words.push(Word {
            gap: gap_start..start,
            text: start..end,
        });
        gap_start = end;
    }
    (words, gap_start..range.end)
}

/// The text of `range` in `text`, which the ranges of [`words`] always are.
fn slice(text: &str, range: Range<usize>) -> &str {
    debug_assert!(
        text.get(range.clone()).is_some(),
        "{range:?} isn't in the text"
    );
    text.get(range).unwrap_or_default()
}

/// The range of `len` words from `index`, with the whitespace before the first.
fn span(words: &[Word], index: usize, len: usize) -> Range<usize> {
    let first = words.get(index);
    let last = index
        .checked_add(len)
        .and_then(|end| end.checked_sub(1))
        .and_then(|last| words.get(last));
    debug_assert!(
        first.is_some() && last.is_some(),
        "the diff names its words"
    );
    match (first, last) {
        (Some(first), Some(last)) => first.gap.start..last.text.end,
        _ => 0..0,
    }
}

/// The lengths of the whole lines that `old` and `new` both start with, and of those that the rest
/// of both ends with. A line ends with `\n`, where a word always ends too.
fn equal_lines(old: &str, new: &str) -> (usize, usize) {
    let (old, new) = (old.as_bytes(), new.as_bytes());
    let is_line_break = |byte: &u8| *byte == b'\n';
    let equal = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    let start = old
        .iter()
        .take(equal)
        .rposition(is_line_break)
        .map_or(0, |line_break| line_break + 1);
    let equal = old
        .iter()
        .skip(start)
        .rev()
        .zip(new.iter().skip(start).rev())
        .take_while(|(old, new)| old == new)
        .count();
    // The equal end starts after its first line break.
    let end = old
        .iter()
        .skip(old.len() - equal)
        .position(is_line_break)
        .map_or(0, |line_break| equal - line_break - 1);
    debug_assert!(start + end <= old.len().min(new.len()));
    (start, end)
}

/// Adds the operations of the diff to a [`TextEditBuilder`], merging the adjacent ones of a kind
/// and putting the deletes of a change before its inserts.
struct Ops<'a> {
    builder: &'a mut TextEditBuilder,
    old: &'a str,
    new: &'a str,
    /// Ranges of `old`.
    equal: Option<Range<usize>>,
    /// Ranges of `old`.
    delete: Option<Range<usize>>,
    /// Ranges of `new`.
    insert: Option<Range<usize>>,
}

impl Ops<'_> {
    fn equal(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.flush_changes();
        if let Some(pending) = Self::extend(&mut self.equal, range) {
            self.builder.equal(slice(self.old, pending));
        }
    }

    fn delete(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.flush_equal();
        if let Some(pending) = Self::extend(&mut self.delete, range) {
            self.builder.delete(slice(self.old, pending));
        }
    }

    fn insert(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.flush_equal();
        if let Some(pending) = Self::extend(&mut self.insert, range) {
            self.builder.insert(slice(self.new, pending));
        }
    }

    /// Extends `slot` by `range`, returning the range it held if `range` doesn't follow it.
    fn extend(slot: &mut Option<Range<usize>>, range: Range<usize>) -> Option<Range<usize>> {
        match slot {
            Some(pending) if pending.end == range.start => {
                pending.end = range.end;
                None
            }
            _ => {
                debug_assert!(slot.is_none(), "an operation skipped part of its text");
                slot.replace(range)
            }
        }
    }

    fn flush_equal(&mut self) {
        if let Some(range) = self.equal.take() {
            self.builder.equal(slice(self.old, range));
        }
    }

    fn flush_changes(&mut self) {
        if let Some(range) = self.delete.take() {
            self.builder.delete(slice(self.old, range));
        }
        if let Some(range) = self.insert.take() {
            self.builder.insert(slice(self.new, range));
        }
    }

    /// The whitespace `old` of the old text and `new` of the new one, as their common prefix and
    /// suffix around a change.
    fn gap(&mut self, old: Range<usize>, new: Range<usize>) {
        let (old_text, new_text) = (slice(self.old, old.clone()), slice(self.new, new.clone()));
        if old_text == new_text {
            self.equal(old);
            return;
        }
        let prefix = old_text
            .char_indices()
            .zip(new_text.chars())
            .find(|((_, old_char), new_char)| old_char != new_char)
            .map_or(old_text.len().min(new_text.len()), |((offset, _), _)| {
                offset
            });
        let (old_rest, new_rest) = (
            old_text.get(prefix..).unwrap_or_default(),
            new_text.get(prefix..).unwrap_or_default(),
        );
        let suffix: usize = old_rest
            .chars()
            .rev()
            .zip(new_rest.chars().rev())
            .take_while(|(old_char, new_char)| old_char == new_char)
            .map(|(old_char, _)| old_char.len_utf8())
            .sum();

        self.equal(old.start..old.start + prefix);
        self.delete(old.start + prefix..old.end - suffix);
        self.insert(new.start + prefix..new.end - suffix);
        self.equal(old.end - suffix..old.end);
    }

    fn finish(mut self) {
        self.flush_equal();
        self.flush_changes();
    }
}

/// Adds the diff of `old` to `new` to `builder`, see the [module](self) and
/// [`TextEdit::from_changed_ranges`](crate::TextEdit::from_changed_ranges).
pub(crate) fn unicode_words_diff(
    builder: &mut TextEditBuilder,
    old: &str,
    new: &str,
    changed: impl IntoIterator<Item = (TextRange, TextRange)>,
) {
    #[cfg(not(target_arch = "wasm32"))]
    let deadline = std::time::Instant::now().checked_add(ALIGNMENT_DURATION_MAX);
    #[cfg(target_arch = "wasm32")]
    let deadline = None;

    let mut ops = Ops {
        builder,
        old,
        new,
        equal: None,
        delete: None,
        insert: None,
    };
    let (mut old_end, mut new_end) = (0, 0);
    for (old_range, new_range) in changed {
        let old_range = Range::<usize>::from(old_range);
        let new_range = Range::<usize>::from(new_range);
        let is_next = old_end <= old_range.start
            && new_end <= new_range.start
            && old.get(old_range.clone()).is_some()
            && new.get(new_range.clone()).is_some();
        if !is_next {
            continue;
        }
        ops.align(old_end..old_range.start, new_end..new_range.start, deadline);
        (old_end, new_end) = (old_range.end, new_range.end);
        ops.align(old_range, new_range, deadline);
    }
    ops.align(old_end..old.len(), new_end..new.len(), deadline);
    ops.finish();

    #[cfg(not(target_arch = "wasm32"))]
    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
        tracing::warn!(
            old_bytes = old.len(),
            new_bytes = new.len(),
            "aligning the words of a diff took longer than {ALIGNMENT_DURATION_MAX:?}, the rest of \
             the diff replaces them as a whole"
        );
    }
}

impl<'a> Ops<'a> {
    /// Adds the diff of `old_range` to `new_range`.
    fn align(
        &mut self,
        old_range: Range<usize>,
        new_range: Range<usize>,
        deadline: Option<std::time::Instant>,
    ) {
        let (old, new): (&'a str, &'a str) = (self.old, self.new);
        let (start, end) =
            equal_lines(slice(old, old_range.clone()), slice(new, new_range.clone()));
        self.equal(old_range.start..old_range.start + start);
        self.align_words(
            old_range.start + start..old_range.end - end,
            new_range.start + start..new_range.end - end,
            deadline,
        );
        self.equal(old_range.end - end..old_range.end);
    }

    /// Adds the diff of the words of `old_range` to those of `new_range`.
    fn align_words(
        &mut self,
        old_range: Range<usize>,
        new_range: Range<usize>,
        deadline: Option<std::time::Instant>,
    ) {
        if old_range.is_empty() && new_range.is_empty() {
            return;
        }
        let (old, new): (&'a str, &'a str) = (self.old, self.new);
        let (old_words, old_end) = words(old, old_range);
        let (new_words, new_end) = words(new, new_range);
        let old_keys: Vec<_> = old_words
            .iter()
            .map(|w| Key(slice(old, w.text.clone())))
            .collect();
        let new_keys: Vec<_> = new_words
            .iter()
            .map(|w| Key(slice(new, w.text.clone())))
            .collect();
        let alignment =
            similar::capture_diff_slices_deadline(Algorithm::Myers, &old_keys, &new_keys, deadline);
        for op in alignment {
            match op {
                DiffOp::Equal {
                    old_index,
                    new_index,
                    len,
                } => {
                    let pairs = old_words
                        .iter()
                        .skip(old_index)
                        .zip(new_words.iter().skip(new_index))
                        .take(len);
                    for (old_word, new_word) in pairs {
                        self.gap(old_word.gap.clone(), new_word.gap.clone());
                        if slice(old, old_word.text.clone()) == slice(new, new_word.text.clone()) {
                            self.equal(old_word.text.clone());
                        } else {
                            self.delete(old_word.text.clone());
                            self.insert(new_word.text.clone());
                        }
                    }
                }
                DiffOp::Delete {
                    old_index, old_len, ..
                } => self.delete(span(&old_words, old_index, old_len)),
                DiffOp::Insert {
                    new_index, new_len, ..
                } => self.insert(span(&new_words, new_index, new_len)),
                DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                } => {
                    // The whitespace before the words is compared like that of equal words.
                    let (old_span, new_span) = (
                        span(&old_words, old_index, old_len),
                        span(&new_words, new_index, new_len),
                    );
                    let (old_gap, new_gap) =
                        match (old_words.get(old_index), new_words.get(new_index)) {
                            (Some(old_word), Some(new_word)) => {
                                (old_word.gap.clone(), new_word.gap.clone())
                            }
                            _ => (
                                old_span.start..old_span.start,
                                new_span.start..new_span.start,
                            ),
                        };
                    self.gap(old_gap.clone(), new_gap.clone());
                    self.delete(old_gap.end..old_span.end);
                    self.insert(new_gap.end..new_span.end);
                }
            }
        }
        self.gap(old_end, new_end);
    }
}

#[cfg(test)]
mod tests {
    use pgls_text_size::{TextRange, TextSize};

    use crate::{ChangeTag, CompressedOp, TextEdit};

    /// The operations of the diff of `old` to `new`, after checking that it turns `old` into
    /// `new`.
    fn ops(old: &str, new: &str) -> Vec<(ChangeTag, String)> {
        let diff = TextEdit::from_unicode_words(old, new);
        assert_eq!(diff.new_string(old), new, "{old:?} -> {new:?}");
        diff.iter()
            .map(|op| match op {
                CompressedOp::DiffOp(op) => (op.tag(), op.text(&diff).to_string()),
                CompressedOp::EqualLines { line_count } => {
                    (ChangeTag::Equal, format!("<{line_count} lines>"))
                }
            })
            .collect()
    }

    #[test]
    fn round_trips() {
        let texts = [
            "",
            " ",
            "\n",
            "select 1;",
            "SELECT 1;",
            "select  1 ;\n",
            "select\n  1;\n",
            "select a, b from t where a = 1 and b = 2;",
            "SELECT\n  a,\n  b\nFROM\n  t\nWHERE\n  a = 1\n  AND b = 2;\n",
            "select 'ünïcödé', \"Ä\" from t;\r\n",
            "select\u{a0}1;\u{2028}select 2;",
            "insert into t values (1, 'a'), (2, 'b');",
            "  \t\n\n  ",
            "-- comment\nselect 1; /* x */",
            "🐘 🐘🐘\n",
        ];
        for old in texts {
            for new in texts {
                ops(old, new);
            }
        }
    }

    /// The ranges only choose what is compared, also ones that don't fit the texts.
    #[test]
    fn any_changed_ranges_turn_the_old_text_into_the_new_one() {
        let texts = ["a\r\nb é;", "A b\n\né ;\n", "\n"];
        let ranges = |text: &str| -> Vec<TextRange> {
            let end = u32::try_from(text.len()).unwrap() + 1;
            (0..=end)
                .flat_map(|start| (start..=end).map(move |end| (start, end)))
                .map(|(start, end)| TextRange::new(start.into(), end.into()))
                .collect()
        };
        for old in texts {
            for new in texts {
                for old_range in ranges(old) {
                    for new_range in ranges(new) {
                        let first = (old_range, new_range);
                        let last = (
                            TextRange::empty(old_range.end()),
                            TextRange::up_to(new_range.end()),
                        );
                        let diff = TextEdit::from_changed_ranges(old, new, [first, last]);
                        assert_eq!(diff.new_string(old), new, "{old:?} {new:?} {first:?}");
                    }
                }
            }
        }
    }

    /// The time of a cast that the formatter rewrites only depends on its statement, and so do the
    /// edits: aligned as one text, this reached `ALIGNMENT_DURATION_MAX`.
    #[test]
    fn many_changed_statements_are_aligned_on_their_own() {
        let (old_line, new_line) = ("select x::int, y;\n", "select cast(x as int), y;\n");
        let count = 20_000;
        let at = |line: &str, i: usize| {
            TextRange::at(
                TextSize::try_from(i * line.len()).unwrap(),
                TextSize::of(line),
            )
        };
        let (old, new) = (old_line.repeat(count), new_line.repeat(count));
        let diff = TextEdit::from_changed_ranges(
            &old,
            &new,
            (0..count).map(|i| (at(old_line, i), at(new_line, i))),
        );
        assert_eq!(diff.new_string(&old), new);
        let longest = diff
            .iter()
            .filter_map(|op| match op {
                CompressedOp::DiffOp(op) if op.tag() != ChangeTag::Equal => {
                    Some(op.text(&diff).len())
                }
                _ => None,
            })
            .max();
        assert!(longest < Some(new_line.len()), "{longest:?}");
    }

    #[test]
    fn whitespace_and_case_change_in_place() {
        assert_eq!(
            ops("SELECT a,  b FROM t;", "select\n  a,\n  b\nfrom\n  t;"),
            [
                (ChangeTag::Delete, "SELECT".into()),
                (ChangeTag::Insert, "select\n ".into()),
                (ChangeTag::Equal, " a,".into()),
                (ChangeTag::Insert, "\n".into()),
                (ChangeTag::Equal, "  b".into()),
                (ChangeTag::Delete, " FROM".into()),
                (ChangeTag::Insert, "\nfrom\n ".into()),
                (ChangeTag::Equal, " t;".into()),
            ]
        );
    }

    #[test]
    fn gaps_keep_their_common_prefix_and_suffix() {
        assert_eq!(
            ops("a\n b", "a\n    b"),
            [
                (ChangeTag::Equal, "a\n ".into()),
                (ChangeTag::Insert, "   ".into()),
                (ChangeTag::Equal, "b".into()),
            ]
        );
    }

    #[test]
    fn words_that_differ() {
        assert_eq!(
            ops("select a from t;", "select b, c from t;"),
            [
                (ChangeTag::Equal, "select ".into()),
                (ChangeTag::Delete, "a".into()),
                (ChangeTag::Insert, "b, c".into()),
                (ChangeTag::Equal, " from t;".into()),
            ]
        );
    }

    #[test]
    fn long_equal_text_is_compressed() {
        let old: String = (0..100).map(|i| format!("select {i};\n")).collect();
        let new = old.replace("select 50;", "SELECT 50;");
        let ops = ops(&old, &new);
        assert!(ops.len() < 10, "{ops:?}");
    }

    /// A statement that the formatter breaks into a line per term: this took 4.4 s with a diff of
    /// all the words, whitespace included.
    #[test]
    fn reformatted_long_statement_is_linear() {
        let terms_count = 16_000;
        let old = format!(
            "SELECT * FROM t WHERE {};",
            (0..terms_count)
                .map(|i| format!("a{i} = {i}"))
                .collect::<Vec<_>>()
                .join(" AND ")
        );
        let new = format!(
            "select\n  *\nfrom\n  t\nwhere\n  {};\n",
            (0..terms_count)
                .map(|i| format!("a{i} = {i}"))
                .collect::<Vec<_>>()
                .join(" and\n  ")
        );
        let start = std::time::Instant::now();
        let ops = ops(&old, &new);
        assert!(ops.len() > terms_count);
        // Generous for debug builds on slow CI machines; the quadratic diff takes minutes here.
        assert!(start.elapsed() < std::time::Duration::from_secs(20));
    }
}
