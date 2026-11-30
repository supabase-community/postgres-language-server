//! The lexer compared with Postgres' scanner, for the lexer's tests, the corpus check and the fuzz
//! target `lexer_vs_scan`.
//!
//! The scanner reads a C string, which ends at the first NUL. The lexer reads on past it, since an
//! editor's text may hold one, so a text with a NUL is compared up to the NUL, lexed on its own:
//! the text Postgres reads.

use pgls_text_size::{TextRange, TextSize};

use crate::{Lexed, SyntaxKind};

/// Why [`Lexed::scanner_difference`] doesn't compare a text with the scanner's tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uncompared {
    /// A psql meta-command, which the scanner reads as SQL.
    MetaCommand,
    /// COPY data, which the scanner reads as SQL.
    CopyData,
    /// A psql variable (`:name`, `:'name'`, ...), which the scanner reads as SQL.
    PsqlVariable,
    /// An `@name` right after an operator, whose `@` the scanner reads into the operator.
    AtParamAfterOperator,
    /// A text that Postgres' scanner rejects, like an unterminated string.
    Rejected,
}

impl Lexed<'_> {
    /// Why [`Lexed::scanner_difference`] doesn't compare the text without scanning it, or `None`
    /// if it does. Of a text with a NUL, the text before it.
    fn uncompared(&self) -> Option<Uncompared> {
        let sql = self.text;
        if let Some(nul) = sql.find('\0') {
            return crate::lex(&sql[..nul]).uncompared();
        }
        if self.kind.contains(&SyntaxKind::META_COMMAND) {
            return Some(Uncompared::MetaCommand);
        }
        if !self.copy_data.is_empty() {
            return Some(Uncompared::CopyData);
        }
        (0..self.len())
            .filter(|&index| self.kind(index) == SyntaxKind::NAMED_PARAM)
            .find_map(|index| {
                if self.text(index).starts_with(':') {
                    return Some(Uncompared::PsqlVariable);
                }
                self.is_at_param_after_operator(index)
                    .then_some(Uncompared::AtParamAfterOperator)
            })
    }

    /// Where the tokens first differ from those of Postgres' scanner (`pgls_query::scan`), or
    /// `None` if they agree, or why the text isn't compared. Whitespace isn't compared. The named parameters `@name` and
    /// `$name` are compared as their prefix and their name, which the scanner reads as two
    /// tokens. Of a text with a NUL, the text before it is compared.
    pub fn scanner_difference(&self) -> Result<Option<TextSize>, Uncompared> {
        if let Some(nul) = self.text.find('\0') {
            return crate::lex(&self.text[..nul]).scanner_difference();
        }
        if let Some(uncompared) = self.uncompared() {
            return Err(uncompared);
        }
        let sql = self.text;
        let scanned = pgls_query::scan(sql).map_err(|_| Uncompared::Rejected)?;
        let compared = |range: &TextRange| !sql[*range].trim().is_empty();
        let scanner = scanned
            .tokens
            .iter()
            .filter_map(|token| token.range())
            .filter(compared);
        let mut lexer = (0..self.len())
            .flat_map(|index| {
                let range = self.range(index);
                if self.kind(index) == SyntaxKind::NAMED_PARAM {
                    let name = range.start() + TextSize::of('@');
                    [
                        Some(TextRange::new(range.start(), name)),
                        Some(TextRange::new(name, range.end())),
                    ]
                } else {
                    [Some(range), None]
                }
            })
            .flatten()
            .filter(compared);
        for scanner in scanner {
            match lexer.next() {
                Some(lexer) if lexer == scanner => {}
                Some(lexer) => return Ok(Some(lexer.start().min(scanner.start()))),
                None => return Ok(Some(scanner.start())),
            }
        }
        Ok(lexer.next().map(|lexer| lexer.start()))
    }
}
