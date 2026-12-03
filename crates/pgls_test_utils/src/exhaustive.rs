//! Every text of up to a number of pieces of an alphabet, for tests that check an oracle on all
//! short texts. The bugs the fuzz targets found in the lexer, the named parameters and the
//! templates needed only 3 to 9 characters, like `.5.`, `--\rx` or `J.$x:i`, which a small
//! alphabet reaches exhaustively, where a fuzzer only reaches them by chance.

/// Every text of up to `len_max` pieces of `alphabet`, shortest first, so that the first text an
/// oracle fails on is one of the shortest. There are `alphabet.len()^len_max` texts of the
/// longest length.
pub struct Texts<'a> {
    alphabet: &'a [&'a str],
    /// The index in `alphabet` of each piece of the next text.
    pieces: Vec<usize>,
    len_max: usize,
}

impl<'a> Texts<'a> {
    pub fn new(alphabet: &'a [&'a str], len_max: usize) -> Self {
        assert!(!alphabet.is_empty(), "an alphabet without pieces");
        Self {
            alphabet,
            pieces: Vec::with_capacity(len_max + 1),
            len_max,
        }
    }
}

impl Iterator for Texts<'_> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        if self.pieces.len() > self.len_max {
            return None;
        }
        // Every piece is an index in `alphabet`.
        let text = self
            .pieces
            .iter()
            .filter_map(|&piece| self.alphabet.get(piece).copied())
            .collect();
        // Counts like an odometer, the last piece first, with one more piece once every piece
        // wraps around.
        let wrapped = self.pieces.iter_mut().rev().all(|piece| {
            *piece = (*piece + 1) % self.alphabet.len();
            *piece == 0
        });
        if wrapped {
            self.pieces.push(0);
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_shortest_first() {
        let texts: Vec<String> = Texts::new(&["a", "bc"], 2).collect();
        assert_eq!(texts, ["", "a", "bc", "aa", "abc", "bca", "bcbc"]);
    }
}
