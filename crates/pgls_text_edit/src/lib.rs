//! Edits of a text: [`TextEdit`], a diff of a whole text, and [`RangeEdit`], which replaces one
//! range.
//!
//! `TextEdit` is taken from [biome's text_edit crate](https://github.com/biomejs/biome)

#![warn(
    rust_2018_idioms,
    unused_lifetimes,
    semicolon_in_expressions_from_macros
)]

mod range_edit;
mod words_diff;

use std::{cmp::Ordering, num::NonZeroU32, ops::Range};

use pgls_text_size::{TextRange, TextSize};
pub use range_edit::RangeEdit;
pub use similar::ChangeTag;

#[derive(Default, Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub struct TextEdit {
    dictionary: String,
    ops: Vec<CompressedOp>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum CompressedOp {
    DiffOp(DiffOp),
    EqualLines { line_count: NonZeroU32 },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum DiffOp {
    Equal { range: TextRange },
    Insert { range: TextRange },
    Delete { range: TextRange },
}

impl DiffOp {
    pub fn tag(self) -> ChangeTag {
        match self {
            DiffOp::Equal { .. } => ChangeTag::Equal,
            DiffOp::Insert { .. } => ChangeTag::Insert,
            DiffOp::Delete { .. } => ChangeTag::Delete,
        }
    }

    pub fn text(self, diff: &TextEdit) -> &str {
        let range = match self {
            DiffOp::Equal { range } => range,
            DiffOp::Insert { range } => range,
            DiffOp::Delete { range } => range,
        };

        diff.get_text(range)
    }
}

#[derive(Debug, Default, Clone)]
pub struct TextEditBuilder {
    index: Vec<TextRange>,
    edit: TextEdit,
}

impl TextEdit {
    /// Convenience method for creating a new [TextEditBuilder]
    pub fn builder() -> TextEditBuilder {
        TextEditBuilder::default()
    }

    /// Create a diff of `old` to `new`, tokenized by Unicode words
    pub fn from_unicode_words(old: &str, new: &str) -> Self {
        let mut builder = Self::builder();
        builder.with_unicode_words_diff(old, new);
        builder.finish()
    }

    /// Create a diff of `old` to `new` like [`TextEdit::from_unicode_words`] that aligns the words
    /// of each pair of ranges in `changed` on their own, like those of a statement and its formatted
    /// text, and the words between the pairs. So the cost of a pair only depends on its own words.
    ///
    /// `changed` are ranges of `old` and of `new`, in order. They only choose what is compared: the
    /// diff turns `old` into `new` whatever they are. A pair that isn't in the texts or not in order
    /// is compared with the text around it.
    pub fn from_changed_ranges(
        old: &str,
        new: &str,
        changed: impl IntoIterator<Item = (TextRange, TextRange)>,
    ) -> Self {
        let mut builder = Self::builder();
        words_diff::unicode_words_diff(&mut builder, old, new, changed);
        builder.finish()
    }

    /// Returns the number of [DiffOp] in this [TextEdit]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Return `true` is this [TextEdit] doesn't contain any [DiffOp]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Returns an [Iterator] over the [DiffOp] of this [TextEdit]
    pub fn iter(&self) -> std::slice::Iter<'_, CompressedOp> {
        self.into_iter()
    }

    /// Return the text value of range interned in this [TextEdit] dictionnary
    pub fn get_text(&self, range: TextRange) -> &str {
        &self.dictionary[range]
    }

    /// The length of the text of `old_string`, the text the edit was made for, that a
    /// [`CompressedOp::EqualLines`] of `line_count` lines at `offset` covers: the rest of the line
    /// at `offset` and `line_count` lines after it. Its lines end at `\n` only, like the lines
    /// that the diff compresses, also where a lone `\r` ends a line of the LSP. `None` if `offset`
    /// isn't in `old_string`.
    ///
    /// Cost: O(covered text).
    pub fn equal_lines_len(
        old_string: &str,
        offset: TextSize,
        line_count: NonZeroU32,
    ) -> Option<TextSize> {
        let rest = old_string.get(usize::from(offset)..)?;
        Some(
            rest.split_inclusive('\n')
                .take(line_count.get() as usize + 1)
                .map(TextSize::of)
                .sum(),
        )
    }

    /// Return the content of the "new" revision of the text represented in
    /// this [TextEdit]. This methods needs to be provided with the "old"
    /// revision of the string since [TextEdit] doesn't store the content of
    /// text sections that are equal between revisions
    pub fn new_string(&self, old_string: &str) -> String {
        let mut output = String::new();
        let mut input_position = TextSize::from(0);

        for op in &self.ops {
            match op {
                CompressedOp::DiffOp(DiffOp::Equal { range }) => {
                    debug_assert_eq!(
                        old_string.get(Range::<usize>::from(TextRange::at(
                            input_position,
                            range.len()
                        ))),
                        Some(&self.dictionary[*range]),
                        "the edit was made for another text"
                    );
                    output.push_str(&self.dictionary[*range]);
                    input_position += range.len();
                }
                CompressedOp::DiffOp(DiffOp::Insert { range }) => {
                    output.push_str(&self.dictionary[*range]);
                }
                CompressedOp::DiffOp(DiffOp::Delete { range }) => {
                    debug_assert_eq!(
                        old_string.get(Range::<usize>::from(TextRange::at(
                            input_position,
                            range.len()
                        ))),
                        Some(&self.dictionary[*range]),
                        "the edit was made for another text"
                    );
                    input_position += range.len();
                }
                CompressedOp::EqualLines { line_count } => {
                    let len = Self::equal_lines_len(old_string, input_position, *line_count)
                        .unwrap_or_default();
                    let range = TextRange::at(input_position, len);
                    output.push_str(
                        old_string
                            .get(Range::<usize>::from(range))
                            .unwrap_or_default(),
                    );
                    input_position += len;
                }
            }
        }
        debug_assert_eq!(
            input_position,
            TextSize::of(old_string),
            "the edit doesn't cover the whole text"
        );

        output
    }
}

impl IntoIterator for TextEdit {
    type Item = CompressedOp;
    type IntoIter = std::vec::IntoIter<CompressedOp>;

    fn into_iter(self) -> Self::IntoIter {
        self.ops.into_iter()
    }
}

impl<'a> IntoIterator for &'a TextEdit {
    type Item = &'a CompressedOp;
    type IntoIter = std::slice::Iter<'a, CompressedOp>;

    fn into_iter(self) -> Self::IntoIter {
        self.ops.iter()
    }
}

impl TextEditBuilder {
    pub fn is_empty(&self) -> bool {
        self.edit.ops.is_empty()
    }

    /// Add a piece of string to the dictionnary, returning the corresponding
    /// range in the dictionnary string
    fn intern(&mut self, value: &str) -> TextRange {
        let value_bytes = value.as_bytes();
        let value_len = TextSize::of(value);

        let index = self.index.binary_search_by(|range| {
            let entry = self.edit.dictionary[*range].as_bytes();

            for (lhs, rhs) in entry.iter().zip(value_bytes) {
                match lhs.cmp(rhs) {
                    Ordering::Equal => continue,
                    ordering => return ordering,
                }
            }

            match entry.len().cmp(&value_bytes.len()) {
                // If all bytes in the shared sub-slice match, the dictionary
                // entry is allowed to be longer than the text being inserted
                Ordering::Greater => Ordering::Equal,
                ordering => ordering,
            }
        });

        match index {
            Ok(index) => {
                #[expect(
                    clippy::indexing_slicing,
                    reason = "`binary_search_by` returns the index of an element in `Ok`"
                )]
                let range = self.index[index];
                let len = value_len.min(range.len());
                TextRange::at(range.start(), len)
            }
            Err(index) => {
                let start = TextSize::of(&self.edit.dictionary);
                self.edit.dictionary.push_str(value);

                let range = TextRange::at(start, value_len);
                self.index.insert(index, range);
                range
            }
        }
    }

    pub fn equal(&mut self, text: &str) {
        match compress_equal_op(text) {
            Some((start, mid, end)) => {
                let start = self.intern(start);
                self.edit
                    .ops
                    .push(CompressedOp::DiffOp(DiffOp::Equal { range: start }));

                self.edit
                    .ops
                    .push(CompressedOp::EqualLines { line_count: mid });

                let end = self.intern(end);
                self.edit
                    .ops
                    .push(CompressedOp::DiffOp(DiffOp::Equal { range: end }));
            }
            None => {
                let range = self.intern(text);
                self.edit
                    .ops
                    .push(CompressedOp::DiffOp(DiffOp::Equal { range }));
            }
        }
    }

    pub fn insert(&mut self, text: &str) {
        let range = self.intern(text);
        self.edit
            .ops
            .push(CompressedOp::DiffOp(DiffOp::Insert { range }));
    }

    pub fn delete(&mut self, text: &str) {
        let range = self.intern(text);
        self.edit
            .ops
            .push(CompressedOp::DiffOp(DiffOp::Delete { range }));
    }

    pub fn replace(&mut self, old: &str, new: &str) {
        self.delete(old);
        self.insert(new);
    }

    pub fn finish(self) -> TextEdit {
        self.edit
    }

    /// A higher level utility function for the text edit builder to generate
    /// mutiple text edit steps (equal, delete and insert) to represent the
    /// diff from the old string to the new string.
    ///
    /// The words are aligned ignoring their whitespace and ASCII case (see `words_diff.rs`): the
    /// cost is linear in the length of the texts plus quadratic in the words that differ.
    pub fn with_unicode_words_diff(&mut self, old: &str, new: &str) {
        words_diff::unicode_words_diff(self, old, new, []);
    }
}

/// Number of lines to keep as [DiffOp::Equal] operations around a
/// [CompressedOp::EqualCompressedLines] operation. This has the effect of
/// making the compressed diff retain a few line of equal content around
/// changes, which is useful for display as it makes it possible to print a few
/// context lines around changes without having to keep the full original text
/// around.
const COMPRESSED_DIFFS_CONTEXT_LINES: usize = 2;

fn compress_equal_op(text: &str) -> Option<(&str, NonZeroU32, &str)> {
    let mut iter = text.split('\n');

    let mut leading_len = COMPRESSED_DIFFS_CONTEXT_LINES;
    for _ in 0..=COMPRESSED_DIFFS_CONTEXT_LINES {
        leading_len += iter.next()?.len();
    }

    let mut trailing_len = COMPRESSED_DIFFS_CONTEXT_LINES;
    for _ in 0..=COMPRESSED_DIFFS_CONTEXT_LINES {
        trailing_len += iter.next_back()?.len();
    }

    let mid_count = iter.count();
    let mid_count = u32::try_from(mid_count).ok()?;
    let mid_count = NonZeroU32::new(mid_count)?;

    let trailing_start = text.len().saturating_sub(trailing_len);

    Some((&text[..leading_len], mid_count, &text[trailing_start..]))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use crate::{TextEdit, compress_equal_op};

    #[test]
    fn compress_short() {
        let output = compress_equal_op(
            "
start 1
start 2
end 1
end 2
",
        );

        assert_eq!(output, None);
    }

    #[test]
    fn compress_long() {
        let output = compress_equal_op(
            "
start 1
start 2
mid 1
mid 2
mid 3
end 1
end 2
",
        );

        assert_eq!(
            output,
            Some((
                "\nstart 1\nstart 2",
                NonZeroU32::new(3).unwrap(),
                "end 1\nend 2\n"
            ))
        );
    }

    #[test]
    fn new_string_compressed() {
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

        let diff = TextEdit::from_unicode_words(OLD, NEW);
        let new_string = diff.new_string(OLD);

        assert_eq!(new_string, NEW);
    }
}
