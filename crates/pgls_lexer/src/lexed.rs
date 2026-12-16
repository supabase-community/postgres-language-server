use pgls_diagnostics::{Diagnostic, MessageAndDescription};
use pgls_text_size::{TextRange, TextSize};

use crate::SyntaxKind;
use crate::lexer::LexerState;

/// Internal error type used during lexing
#[derive(Debug, Clone)]
pub(crate) struct LexError {
    pub msg: String,
    pub token: u32,
}

/// A specialized diagnostic for lex errors.
#[derive(Clone, Debug, Diagnostic, PartialEq)]
#[diagnostic(category = "syntax", severity = Error)]
pub struct LexDiagnostic {
    /// The location where the error is occurred
    #[location(span)]
    pub span: TextRange,
    #[message]
    #[description]
    pub message: MessageAndDescription,
}

/// Result of lexing a string, providing access to tokens and diagnostics
#[derive(Debug)]
pub struct Lexed<'a> {
    pub(crate) text: &'a str,
    pub(crate) kind: Vec<SyntaxKind>,
    pub(crate) start: Vec<u32>,
    pub(crate) error: Vec<LexError>,
    pub(crate) line_ending_counts: Vec<usize>,
    pub(crate) has_blank_line: bool,
    pub(crate) has_copy: bool,
    /// The indices of the `COPY_DATA` tokens.
    pub(crate) copy_data: Vec<u32>,
    /// The indices of the `;` tokens that don't end psql's statement, see
    /// [`Lexed::block_semicolons`].
    pub(crate) block_semicolons: Vec<u32>,
    pub(crate) end_state: LexerState,
}

impl<'a> Lexed<'a> {
    /// Returns the number of tokens
    pub fn len(&self) -> usize {
        self.kind.len()
    }

    /// Returns true if there are no tokens
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns an iterator over token kinds
    pub fn tokens(&self) -> impl Iterator<Item = SyntaxKind> + '_ {
        self.kind.iter().copied()
    }

    /// Returns the kind of token at the given index, `EOF` past the last token
    pub fn kind(&self, idx: usize) -> SyntaxKind {
        self.kind.get(idx).copied().unwrap_or(SyntaxKind::EOF)
    }

    /// Returns the number of line endings in the token at the given index, 0 if it isn't a line
    /// ending
    pub fn line_ending_count(&self, idx: usize) -> usize {
        debug_assert!(self.kind(idx) == SyntaxKind::LINE_ENDING);
        self.line_ending_counts.get(idx).copied().unwrap_or(0)
    }

    /// Returns whether the source contains at least one blank line.
    pub fn has_blank_line(&self) -> bool {
        self.has_blank_line
    }

    /// Returns whether the first word of a statement is `COPY`, or `\copy` a meta-command, as
    /// psql reads them to tell `COPY … FROM STDIN`. Its data, if any, depends on the rest of the
    /// statement and the lines after it.
    pub fn has_copy(&self) -> bool {
        self.has_copy
    }

    /// The lexer's state after the last token, from which a lex of the text after it goes on,
    /// see [`crate::Lexer::with_state`]. That of the whole lex for a [`Lexed::suffix`].
    pub fn end_state(&self) -> LexerState {
        self.end_state
    }

    /// The offsets of the `;` outside parentheses that don't end psql's statement, since they
    /// are in a `BEGIN … END` block of `CREATE [OR REPLACE] FUNCTION|PROCEDURE`, as in `create
    /// function f() begin atomic select 1; end;`. A statement starts after the others, and with
    /// it psql's search for `COPY … FROM STDIN`. Like [`Lexed::has_copy`], they depend on the
    /// statements, so a [`Lexed::suffix`] has none.
    pub fn block_semicolons(&self) -> impl Iterator<Item = TextSize> + '_ {
        self.block_semicolons
            .iter()
            .map(|&token| self.text_range(token as usize).start())
    }

    /// Returns the text ranges of the COPY data blocks.
    pub fn copy_data(&self) -> impl Iterator<Item = TextRange> + '_ {
        self.copy_data
            .iter()
            .map(|&token| self.text_range(token as usize))
    }

    /// Returns the text range of token at the given index, an empty range at the end of the text
    /// for `EOF` and past the last token
    pub fn range(&self, idx: usize) -> TextRange {
        self.text_range(idx)
    }

    /// Whether the token at `idx` is an `@name` right after an operator character, like the `@a`
    /// of `@@a`: Postgres' scanner reads the `@` into the operator, so it's no parameter.
    pub fn is_at_param_after_operator(&self, idx: usize) -> bool {
        self.kind(idx) == SyntaxKind::NAMED_PARAM
            && self.text(idx).starts_with('@')
            && self
                .text
                .get(..usize::from(self.range(idx).start()))
                .is_some_and(|before| {
                    before.ends_with(|c| pgls_tokenizer::CharClass::OpChar.contains(c))
                })
    }

    /// Returns the text of token at the given index, empty for `EOF` and past the last token
    pub fn text(&self, idx: usize) -> &str {
        let range = self.text_range(idx);
        self.text
            .get(usize::from(range.start())..usize::from(range.end()))
            .unwrap_or_default()
    }

    /// Returns the text from the start of the token at `from` up to the start of the token at
    /// `to`, empty if `to` comes first
    pub fn text_between(&self, from: usize, to: usize) -> &str {
        let (start, end) = (self.text_range(from).start(), self.text_range(to).start());
        self.text
            .get(usize::from(start)..usize::from(end))
            .unwrap_or_default()
    }

    /// Returns all lexing errors with their text ranges
    pub fn errors(&self) -> Vec<LexDiagnostic> {
        self.error
            .iter()
            .map(|it| LexDiagnostic {
                message: it.msg.as_str().into(),
                span: self.text_range(it.token as usize),
            })
            .collect()
    }

    /// The tokens from the one that starts at `from` on, as `Lexer::without_copy_data(&text[from..])
    /// .lex()` gives them, if this is a lex without COPY data. The tokenizer
    /// reads each token from its first character on, so the tokens after `from` don't depend on
    /// the text before it. Only [`Lexed::has_copy`] and [`Lexed::block_semicolons`] do: they
    /// are false and empty here, since this doesn't follow the statements. `None` if no token
    /// starts at `from`. Cost: a copy of the tokens from `from` on, no lexing.
    pub fn suffix(&self, from: TextSize) -> Option<Lexed<'a>> {
        debug_assert!(
            self.copy_data.is_empty(),
            "a suffix of a lex with COPY data"
        );
        let from_u32 = u32::from(from);
        let first = self.start.binary_search(&from_u32).ok()?;
        let text = self.text.get(usize::from(from)..)?;
        let kind = self.kind.get(first..)?.to_vec();
        let line_ending_counts = self.line_ending_counts.get(first..)?.to_vec();
        let has_blank_line = kind
            .iter()
            .zip(&line_ending_counts)
            .any(|(&kind, &count)| kind == SyntaxKind::LINE_ENDING && count >= 2);
        let first_u32 = first as u32;
        Some(Lexed {
            text,
            kind,
            start: self
                .start
                .get(first..)?
                .iter()
                .map(|&start| start - from_u32)
                .collect(),
            error: self
                .error
                .iter()
                .filter(|error| error.token >= first_u32)
                .map(|error| LexError {
                    msg: error.msg.clone(),
                    token: error.token - first_u32,
                })
                .collect(),
            line_ending_counts,
            has_blank_line,
            has_copy: false,
            copy_data: Vec::new(),
            block_semicolons: Vec::new(),
            end_state: self.end_state,
        })
    }

    /// Whether `other` has the same tokens, text, errors and blank lines as `self`: all but
    /// [`Lexed::has_copy`], [`Lexed::block_semicolons`] and [`Lexed::end_state`], see
    /// [`Lexed::suffix`].
    pub fn same_tokens(&self, other: &Lexed) -> bool {
        self.text == other.text
            && self.kind == other.kind
            && self.start == other.start
            && self.line_ending_counts == other.line_ending_counts
            && self.has_blank_line == other.has_blank_line
            && self.copy_data == other.copy_data
            && self.error.len() == other.error.len()
            && self
                .error
                .iter()
                .zip(&other.error)
                .all(|(a, b)| a.token == b.token && a.msg == b.msg)
    }

    /// A token ends where the next one starts, and `EOF` at the end of the text.
    pub(crate) fn text_range(&self, i: usize) -> TextRange {
        let end = TextSize::of(self.text);
        let start = |i: usize| self.start.get(i).map_or(end, |&start| start.into());
        TextRange::new(start(i), start(i + 1))
    }
}
