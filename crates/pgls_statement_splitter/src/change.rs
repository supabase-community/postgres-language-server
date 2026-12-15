use pgls_lexer::{Lexed, Lexer};

/// Compared in blocks first, which is much faster than byte by byte.
const COMPARE_BLOCK_BYTES: usize = 64;

/// How far past a change [`TextChange::resync`] looks for a token that starts at the same place
/// in the old and the new text, in bytes. A quote or a comment opened above the rest of a file
/// pairs with the quotes after it to the end of the file, so the tokens never line up again.
pub(crate) const RESYNC_BYTES_MAX: usize = 64 * 1024;

/// How far past a change [`TextChange::resync`] lexes first, in bytes. It lexes
/// [`RESYNC_WINDOW_GROWTH`] times as far each time that's not far enough, up to
/// [`RESYNC_BYTES_MAX`]. Most changes line up at the next token, a comment at the end of its
/// line.
const RESYNC_WINDOW_BYTES: usize = 256;
const RESYNC_WINDOW_GROWTH: usize = 16;

/// The part of a text that an edit changed: the bytes `start..old_end` of the old text became
/// `start..new_end` of the new one, and the text before and after them is the same. The change is
/// the text between the longest common prefix and the longest common suffix that doesn't overlap
/// it, both ends on a char boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextChange {
    pub start: usize,
    pub old_end: usize,
    pub new_end: usize,
}

impl TextChange {
    pub fn between(old: &str, new: &str) -> Self {
        let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());
        let mut start = Self::common_prefix(old_bytes, new_bytes);
        while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
            start -= 1;
        }
        // The suffix is searched only after the prefix, so the two don't overlap: in `aa` → `aaa`
        // both would otherwise cover the whole of `old`.
        let max_suffix = old.len().min(new.len()) - start;
        let mut suffix = Self::common_suffix(
            old_bytes.get(old.len() - max_suffix..).unwrap_or_default(),
            new_bytes.get(new.len() - max_suffix..).unwrap_or_default(),
        );
        while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)
        {
            suffix -= 1;
        }
        Self {
            start,
            old_end: old.len() - suffix,
            new_end: new.len() - suffix,
        }
    }

    /// Whether the texts are the same.
    pub fn is_empty(&self) -> bool {
        self.old_end == self.start && self.new_end == self.start
    }

    /// The change widened to the tokens it changes: from the first token that differs between
    /// `old` and `new` to the first token after the change that starts at the same place in
    /// both. A quote, a comment or a psql command that the change opens or closes changes the
    /// tokens after it, up to where they line up again: the end of the line for a line comment,
    /// the next quote for a string. The tokenizer reads each token from its first character on,
    /// with no state from the tokens before it, and the text after the change is the same. So
    /// from that token on, both texts lex to the same tokens, shifted, and the widened change is
    /// one for the tokens too. The lexer's COPY tracking is left out, see
    /// [`Lexer::without_copy_data`]: the caller keeps COPY out of the change.
    ///
    /// `from` is a token start at or before the change in both texts, from which on both are
    /// lexed: the tokens before it are the same. If the tokens don't line up before the end of
    /// both texts, the change runs to their ends. `None` if they don't line up within
    /// [`RESYNC_BYTES_MAX`] after the change, like after a quote opened above the quotes of the
    /// rest of the file.
    ///
    /// Cost: two lexes from `from` to [`RESYNC_WINDOW_BYTES`] past the change, repeated
    /// [`RESYNC_WINDOW_GROWTH`] times as far while the tokens don't line up in them, up to
    /// [`RESYNC_BYTES_MAX`]: about twice the text up to where they line up, plus the window. A
    /// token that runs past the window, like a dollar quote opened above the rest of the file, is
    /// read to its end, at most once past the limit. On a 20k-statement file (1.9 MB), a keystroke
    /// whose tokens line up splits incrementally in 0.3–0.6 ms in all, as one that touches no
    /// quote. One whose tokens don't line up costs 1.5 ms on average, at most 3.5 ms, before the
    /// full split of 35–50 ms.
    pub(crate) fn resync(self, old: &str, new: &str, from: usize) -> Option<Self> {
        debug_assert!(from <= self.start, "{from} after the change {self:?}");
        let (old_rest, new_rest) = (old.get(from..)?, new.get(from..)?);
        // Offsets into the rests.
        let (old_end, new_end) = (
            self.old_end.checked_sub(from)?,
            self.new_end.checked_sub(from)?,
        );
        let mut window = RESYNC_WINDOW_BYTES;
        loop {
            let old_lexed = Lexer::new(old_rest)
                .without_copy_data()
                .up_to(old_end + window)
                .lex();
            let new_lexed = Lexer::new(new_rest)
                .without_copy_data()
                .up_to(new_end + window)
                .lex();
            if let Some(lined_up) = Self::lined_up(&old_lexed, old_end, &new_lexed, new_end) {
                let resynced = Self {
                    start: self.start.min(from.saturating_add(lined_up.start)),
                    old_end: from + lined_up.old_end,
                    new_end: from + lined_up.new_end,
                };
                debug_assert!(
                    resynced.old_end >= self.old_end
                        && resynced.new_end >= self.new_end
                        && old.get(resynced.old_end..) == new.get(resynced.new_end..),
                    "{resynced:?} doesn't cover {self:?}"
                );
                return Some(resynced);
            }
            let past_limit = |lexed: &Lexed, end: usize| {
                usize::from(lexed.range(lexed.len()).end()) > end + RESYNC_BYTES_MAX
            };
            if window >= RESYNC_BYTES_MAX
                || past_limit(&old_lexed, old_end)
                || past_limit(&new_lexed, new_end)
            {
                tracing::debug!(
                    "split_edited: splitting all of the text, the tokens don't line up within \
                     {RESYNC_BYTES_MAX} bytes after the change"
                );
                return None;
            }
            window *= RESYNC_WINDOW_GROWTH;
        }
    }

    /// The change between two lexes from the same token start, see [`TextChange::resync`]:
    /// `start` is where the first token that differs starts, or `usize::MAX` if none does, and
    /// `old_end` and `new_end` are the first token start at or after `old_end` in `old` that
    /// `new` has too, at or after `new_end` and shifted by the change in length. The last token
    /// of a lex up to an offset starts where the lex ends, which is a token start of the whole
    /// text too. `None` if there is no such token start in the lexes. Cost: a walk over the
    /// tokens of both.
    fn lined_up(old: &Lexed, old_end: usize, new: &Lexed, new_end: usize) -> Option<Self> {
        let start_of = |lexed: &Lexed, idx: usize| usize::from(lexed.range(idx).start());
        let start = (0..old.len().min(new.len()))
            .find(|&idx| old.kind(idx) != new.kind(idx) || old.range(idx) != new.range(idx))
            .map_or(usize::MAX, |idx| start_of(old, idx));
        let mut new_idx = 0;
        for old_idx in 0..old.len() {
            let old_start = start_of(old, old_idx);
            if old_start < old_end {
                continue;
            }
            let shifted = old_start - old_end + new_end;
            while new_idx < new.len() && start_of(new, new_idx) < shifted {
                new_idx += 1;
            }
            if new_idx < new.len() && start_of(new, new_idx) == shifted {
                return Some(Self {
                    start,
                    old_end: old_start,
                    new_end: shifted,
                });
            }
        }
        None
    }

    /// The length of the longest common prefix of `a` and `b`.
    fn common_prefix(a: &[u8], b: &[u8]) -> usize {
        let equal = a
            .as_chunks::<COMPARE_BLOCK_BYTES>()
            .0
            .iter()
            .zip(b.as_chunks::<COMPARE_BLOCK_BYTES>().0)
            .take_while(|(a, b)| a == b)
            .count()
            * COMPARE_BLOCK_BYTES;
        equal
            + a.iter()
                .zip(b)
                .skip(equal)
                .take_while(|(a, b)| a == b)
                .count()
    }

    /// The length of the longest common suffix of `a` and `b`, which have the same length.
    fn common_suffix(a: &[u8], b: &[u8]) -> usize {
        // `as_rchunks` puts the remainder at the start; its chunks run to the end.
        let equal = a
            .as_rchunks::<COMPARE_BLOCK_BYTES>()
            .1
            .iter()
            .rev()
            .zip(b.as_rchunks::<COMPARE_BLOCK_BYTES>().1.iter().rev())
            .take_while(|(a, b)| a == b)
            .count()
            * COMPARE_BLOCK_BYTES;
        // Compare the rest on the bytes before the equal blocks: `skip(equal)` on the reversed,
        // zipped bytes would step through every byte of the blocks.
        let (Some(a), Some(b)) = (a.get(..a.len() - equal), b.get(..b.len() - equal)) else {
            return equal;
        };
        equal
            + a.iter()
                .rev()
                .zip(b.iter().rev())
                .take_while(|(a, b)| a == b)
                .count()
    }
}

#[cfg(test)]
mod tests {
    use super::TextChange;

    fn change(old: &str, new: &str) -> (usize, usize, usize) {
        let change = TextChange::between(old, new);
        (change.start, change.old_end, change.new_end)
    }

    #[test]
    fn between_finds_the_changed_bytes_on_char_boundaries() {
        let long = "select 1;\n".repeat(20);
        let n = long.len();
        assert!(TextChange::between("", "").is_empty());
        assert!(TextChange::between(&long, &long).is_empty());
        assert_eq!(change(&long, "select 2;"), (7, n, 9));
        assert_eq!(
            change(&format!("{long}x"), &format!("{long}y")),
            (n, n + 1, n + 1)
        );
        // The prefix comes first, so the suffix doesn't overlap it.
        assert_eq!(change("aa", "aaa"), (2, 2, 3));
        // `ä` and `ö` share their first byte, so the change starts at that byte.
        assert_eq!(
            change(&format!("{long}ä{long}"), &format!("{long}ö{long}")),
            (n, n + 2, n + 2)
        );
    }
}
