//! What the fuzz targets share.

use std::io::Write;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use pgls_lexer::SyntaxKind;
use pgls_text_size::{TextRange, TextSize};
use pgls_tokenizer::Keyword;

/// A reason why a target's oracle skips an input: the oracle doesn't check such inputs, so a bug
/// in them goes unnoticed. [`Skips`] prints how often each happened.
pub struct Skip {
    reason: &'static str,
    count: AtomicU64,
}

impl Skip {
    pub const fn new(reason: &'static str) -> Self {
        Self {
            reason,
            count: AtomicU64::new(0),
        }
    }

    /// Counts one skipped input.
    pub fn count(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

/// The skips of a target, printed to stderr when the fuzzer exits after a run, next to
/// libFuzzer's count of the inputs it ran (`Done <n> runs`). A crash exits without them.
pub struct Skips {
    target: &'static str,
    skips: &'static [&'static Skip],
}

/// The skips [`Skips::print_at_exit`] prints.
static PRINTED: OnceLock<&'static Skips> = OnceLock::new();

impl Skips {
    pub const fn new(target: &'static str, skips: &'static [&'static Skip]) -> Self {
        Self { target, skips }
    }

    /// Prints the counts when the process exits, as libFuzzer does with `exit` at the end of a
    /// run. Call it from the `init` of `fuzz_target!`.
    pub fn print_at_exit(&'static self) {
        if PRINTED.set(self).is_ok() {
            // SAFETY: `print` is a function without arguments that doesn't unwind.
            unsafe { libc::atexit(Self::print) };
        }
    }

    extern "C" fn print() {
        let Some(skips) = PRINTED.get() else {
            return;
        };
        // Writes that fail are dropped: a panic can't unwind out of `atexit`.
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{}: skipped inputs by reason", skips.target);
        for skip in skips.skips {
            let count = skip.count.load(Ordering::Relaxed);
            let _ = writeln!(stderr, "  {count:>10}  {}", skip.reason);
        }
    }
}

/// Mutates SQL at the boundaries of `pgls_lexer`'s tokens and of statements, for a target whose
/// oracles only compare text that is nearly SQL. libFuzzer's byte edits mostly break a word
/// (`SELECJ`), so the parser rejects most of what they make of SQL. Deterministic in the seed
/// libFuzzer passes, as it requires of a custom mutator.
pub struct TokenMutator {
    state: u64,
}

/// An input's tokens, without trivia, and its statements: the text between `;` tokens, each with
/// its `;`. Cheaper than the splitter's, which recovers from errors.
struct Boundaries {
    tokens: Vec<TextRange>,
    statements: Vec<TextRange>,
}

impl Boundaries {
    /// The boundaries of `sql`. Cost: one lexing, O(len).
    fn of(sql: &str) -> Self {
        let lexed = pgls_lexer::Lexer::file(sql).lex();
        let mut tokens = Vec::new();
        let mut statements = Vec::new();
        let mut statement: Option<TextRange> = None;
        // At most one token per byte: the inputs are at most `TokenMutator::INPUT_LEN_MAX` bytes.
        for index in 0..lexed.len() {
            let kind = lexed.kind(index);
            let range = lexed.range(index);
            if kind.is_trivia() || kind == SyntaxKind::EOF || range.is_empty() {
                continue;
            }
            tokens.push(range);
            let covered = statement.map_or(range, |statement| statement.cover(range));
            if kind == SyntaxKind::SEMICOLON {
                statements.push(covered);
                statement = None;
            } else {
                statement = Some(covered);
            }
        }
        statements.extend(statement);
        Self { tokens, statements }
    }
}

impl TokenMutator {
    /// The share of mutations that are token edits, in percent; libFuzzer's mutator does the
    /// others, which keep finding what the token edits can't, like a broken quote.
    const TOKEN_EDIT_PERCENT: u64 = 50;
    /// The most edits tried for one whose text the filter keeps.
    const EDIT_TRIES_MAX: usize = 4;
    /// Longer inputs are left to libFuzzer's mutator and crossover. libFuzzer's `-max_len` of
    /// `just fuzz` is the same.
    const INPUT_LEN_MAX: usize = 4096;
    /// Statement keywords and the tokens around statements, inserted as often as all the other
    /// keywords together.
    const FAVOURED: &[&str] = &[
        "select",
        "insert",
        "update",
        "delete",
        "create",
        "alter",
        "with",
        "begin",
        "end",
        "case",
        "atomic",
        ";",
        "(",
        ")",
        ",",
        ".",
        "into",
        "as",
        "from",
        "table",
        "values",
        "set",
        "union",
        "all",
        "returning",
        "over",
        "when",
        "then",
        "copy",
        "do",
        "$$",
        "'x'",
        "x",
        "1",
    ];

    pub fn new(seed: u32) -> Self {
        Self {
            state: u64::from(seed).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        }
    }

    /// Writes an edit of `data[..size]` at token boundaries into `data` and returns its length,
    /// at most `max_size`. Of up to [`Self::EDIT_TRIES_MAX`] edits, it's the first whose text
    /// `keep` keeps, else the first. `None` leaves the mutation to libFuzzer's `fuzzer_mutate`:
    /// for about half of the seeds, and for input that isn't UTF-8 or is longer than
    /// [`Self::INPUT_LEN_MAX`]. Cost: one lexing and up to [`Self::EDIT_TRIES_MAX`] edits and
    /// calls of `keep`.
    pub fn mutate(
        &mut self,
        data: &mut [u8],
        size: usize,
        max_size: usize,
        keep: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        if self.next() % 100 >= Self::TOKEN_EDIT_PERCENT || size > Self::INPUT_LEN_MAX {
            return None;
        }
        let sql = std::str::from_utf8(data.get(..size)?).ok()?;
        let boundaries = Boundaries::of(sql);
        let mut first = None;
        for _ in 0..Self::EDIT_TRIES_MAX {
            let Some(edit) = self
                .edit(sql, &boundaries)
                .filter(|edit| edit.len() <= max_size)
            else {
                continue;
            };
            if keep(&edit) {
                first = Some(edit);
                break;
            }
            first.get_or_insert(edit);
        }
        let edit = first?;
        data.get_mut(..edit.len())?.copy_from_slice(edit.as_bytes());
        Some(edit.len())
    }

    /// Writes a crossover of `data1` and `data2` into `out`, cut to its length at a char boundary,
    /// and returns its length: a statement of `data2` in place of or before one of `data1`, or
    /// the statements of `data1` up to one followed by those of `data2` from one. Input without
    /// statements, not UTF-8 or longer than [`Self::INPUT_LEN_MAX`] is spliced at random bytes
    /// instead. Cost: one lexing of each.
    pub fn crossover(&mut self, data1: &[u8], data2: &[u8], out: &mut [u8]) -> usize {
        let text = match (std::str::from_utf8(data1), std::str::from_utf8(data2)) {
            (Ok(sql1), Ok(sql2))
                if sql1.len() <= Self::INPUT_LEN_MAX && sql2.len() <= Self::INPUT_LEN_MAX =>
            {
                self.cross_statements(sql1, sql2)
            }
            _ => None,
        };
        let Some(text) = text else {
            let from1 = data1.get(..self.below(data1.len() + 1)).unwrap_or_default();
            let from2 = data2.get(self.below(data2.len() + 1)..).unwrap_or_default();
            let len = (from1.len() + from2.len()).min(out.len());
            for (byte, from) in out.iter_mut().zip(from1.iter().chain(from2)) {
                *byte = *from;
            }
            return len;
        };
        let len = text.floor_char_boundary(out.len());
        if let (Some(out), Some(text)) = (out.get_mut(..len), text.as_bytes().get(..len)) {
            out.copy_from_slice(text);
        }
        len
    }

    fn cross_statements(&mut self, sql1: &str, sql2: &str) -> Option<String> {
        let statements1 = Boundaries::of(sql1).statements;
        let statements2 = Boundaries::of(sql2).statements;
        let into = statements1.get(self.below(statements1.len()))?;
        let from = statements2.get(self.below(statements2.len()))?;
        let statement = sql2.get(Range::<usize>::from(*from))?;
        Some(match self.below(3) {
            0 => Self::splice(sql1, *into, statement)?,
            1 => Self::splice(
                sql1,
                TextRange::empty(into.start()),
                &format!("{statement}\n"),
            )?,
            _ => format!(
                "{}\n{}",
                sql1.get(..usize::from(into.end()))?,
                sql2.get(usize::from(from.start())..)?
            ),
        })
    }

    /// One edit of `sql` at token or statement boundaries, or `None` if the one picked doesn't
    /// apply, like a swap with the token after the last.
    fn edit(&mut self, sql: &str, boundaries: &Boundaries) -> Option<String> {
        let tokens = &boundaries.tokens;
        if tokens.is_empty() {
            return Some(format!("{} ", self.word()));
        }
        let index = self.below(tokens.len());
        let token = *tokens.get(index)?;
        let text = sql.get(Range::<usize>::from(token))?;
        let end = TextRange::empty(token.end());
        match self.below(9) {
            // Delete a token.
            0 => Self::splice(sql, token, ""),
            // Duplicate a token.
            1 => Self::splice(sql, end, &format!(" {text}")),
            // Replace a token with another of the input.
            2 => {
                let other = *tokens.get(self.below(tokens.len()))?;
                Self::splice(sql, token, sql.get(Range::<usize>::from(other))?)
            }
            // Insert a keyword before a token.
            3 => {
                let word = self.word();
                Self::splice(sql, TextRange::empty(token.start()), &format!("{word} "))
            }
            // Replace a token with a keyword.
            4 => {
                let word = self.word();
                Self::splice(sql, token, word)
            }
            // Swap a token with the next one.
            5 => {
                let next = *tokens.get(index + 1)?;
                let between = sql.get(usize::from(token.end())..usize::from(next.start()))?;
                let swapped = format!("{}{between}{text}", sql.get(Range::<usize>::from(next))?);
                Self::splice(sql, token.cover(next), &swapped)
            }
            // Delete, duplicate or move a statement.
            6 | 7 => self.edit_statement(sql, &boundaries.statements),
            // Remove a `;`, or replace it with a blank line.
            _ if text == ";" => {
                let with = if self.below(2) == 0 { "" } else { "\n\n" };
                Self::splice(sql, token, with)
            }
            // Insert a `;` or a line break after a token.
            _ => {
                let with = if self.below(2) == 0 { ";" } else { "\n" };
                Self::splice(sql, end, with)
            }
        }
    }

    fn edit_statement(&mut self, sql: &str, statements: &[TextRange]) -> Option<String> {
        let statement = *statements.get(self.below(statements.len()))?;
        let text = sql.get(Range::<usize>::from(statement))?;
        match self.below(3) {
            0 => Self::splice(sql, statement, ""),
            1 => Self::splice(sql, TextRange::empty(statement.end()), &format!("\n{text}")),
            // Before another statement, then deleted where it was.
            _ => {
                let before = statements.get(self.below(statements.len()))?.start();
                let inserted = format!("{text}\n");
                let moved = Self::splice(sql, TextRange::empty(before), &inserted)?;
                let shift = if before <= statement.start() {
                    TextSize::of(inserted.as_str())
                } else {
                    TextSize::from(0)
                };
                Self::splice(&moved, statement + shift, "")
            }
        }
    }

    /// `sql` with `range` replaced by `with`, or `None` if `range` is out of `sql` or off its
    /// char boundaries.
    fn splice(sql: &str, range: TextRange, with: &str) -> Option<String> {
        let before = sql.get(..usize::from(range.start()))?;
        let after = sql.get(usize::from(range.end())..)?;
        Some(format!("{before}{with}{after}"))
    }

    /// A statement keyword or token of [`Self::FAVOURED`] or any keyword, half of the time each.
    fn word(&mut self) -> &'static str {
        if self.below(2) == 0 {
            Self::FAVOURED
                .get(self.below(Self::FAVOURED.len()))
                .copied()
                .unwrap_or("select")
        } else {
            Keyword::ALL
                .get(self.below(Keyword::ALL.len()))
                .map_or("select", |keyword| keyword.name)
        }
    }

    /// A number below `n`, or 0 if `n` is 0.
    fn below(&mut self, n: usize) -> usize {
        match u64::try_from(n) {
            Ok(n) if n > 0 => usize::try_from(self.next() % n).unwrap_or(0),
            _ => 0,
        }
    }

    /// The next number of a SplitMix64 sequence.
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut x = self.state;
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::TokenMutator;

    const INPUTS: &[&str] = &[
        "",
        "select 1",
        "select a, b from t where x = 'é';\ninsert into t values (1);\ncreate table u (a int);",
        "with x as (select 1) select * from x; update t set a = 1 returning *",
        "SELECJ 1;; ;",
    ];

    /// libFuzzer replays a mutation from its seed.
    #[test]
    fn mutations_are_deterministic_in_the_seed() {
        for seed in 0..500 {
            for input in INPUTS {
                let mutate = || {
                    let mut data = input.as_bytes().to_vec();
                    data.resize(4096, 0);
                    let len = TokenMutator::new(seed)
                        .mutate(&mut data, input.len(), 4096, |sql| sql.len() % 2 == 0);
                    len.map(|len| data[..len].to_vec())
                };
                assert_eq!(mutate(), mutate(), "seed {seed}, {input:?}");
                let cross = || {
                    let mut out = vec![0; 4096];
                    let len = TokenMutator::new(seed).crossover(
                        input.as_bytes(),
                        INPUTS[seed as usize % INPUTS.len()].as_bytes(),
                        &mut out,
                    );
                    out[..len].to_vec()
                };
                assert_eq!(cross(), cross(), "seed {seed}, {input:?}");
            }
        }
    }

    #[test]
    fn mutations_fit_max_size() {
        let mut edited = 0;
        for seed in 0..2000 {
            for input in INPUTS {
                for max_size in [input.len(), input.len() + 3, 4096] {
                    let mut data = input.as_bytes().to_vec();
                    data.resize(max_size, 0);
                    if let Some(len) =
                        TokenMutator::new(seed).mutate(&mut data, input.len(), max_size, |_| true)
                    {
                        assert!(len <= max_size, "seed {seed}, {input:?}, {max_size}");
                        assert!(std::str::from_utf8(&data[..len]).is_ok());
                        edited += 1;
                    }
                    let mut out = vec![0; max_size];
                    let len = TokenMutator::new(seed).crossover(
                        input.as_bytes(),
                        INPUTS[seed as usize % INPUTS.len()].as_bytes(),
                        &mut out,
                    );
                    assert!(len <= max_size, "seed {seed}, {input:?}, {max_size}");
                }
            }
        }
        assert!(edited > 0);
    }
}
