//! The lexer compared with Postgres' scanner, for the lexer's tests, the corpus check and the fuzz
//! target `lexer_vs_scan`.
//!
//! The scanner reads a C string, which ends at the first NUL. The lexer reads on past it, since an
//! editor's text may hold one, so a text with a NUL is compared up to the NUL, lexed on its own:
//! the text Postgres reads.

use pgls_query::protobuf::{KeywordKind, ScanToken, Token};
use pgls_text_size::{TextRange, TextSize};

use crate::{Lexed, Lexer, SyntaxKind};

/// What a token is, as coarsely as both the lexer and the scanner tell it. The scanner reads an
/// integer too large for an `int` as a float, and the lexer doesn't tell an operator from the
/// punctuation it is made of, so these are one class each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenClass {
    Keyword,
    Identifier,
    String,
    Number,
    Parameter,
    Comment,
    Operator,
}

impl TokenClass {
    /// The class of a token of the scanner, whose numbers are Bison's.
    fn scanned(token: &ScanToken) -> Self {
        if token.keyword_kind() != KeywordKind::NoKeyword {
            return Self::Keyword;
        }
        match token.token() {
            Token::Ident | Token::Uident => Self::Identifier,
            Token::Sconst | Token::Usconst | Token::Bconst | Token::Xconst => Self::String,
            Token::Iconst | Token::Fconst => Self::Number,
            Token::Param => Self::Parameter,
            Token::SqlComment | Token::CComment => Self::Comment,
            _ => Self::Operator,
        }
    }

    /// The class of a word of the lexer with `after` after it: a keyword or an identifier, see
    /// [`SyntaxKind::word`].
    fn word(text: &str, after: &str) -> Self {
        match SyntaxKind::word(text, after) {
            SyntaxKind::IDENT => Self::Identifier,
            _ => Self::Keyword,
        }
    }
}

/// Why [`Lexed::scanner_difference`] doesn't compare a text with the scanner's tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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
            return Lexer::file(&sql[..nul]).lex().uncompared();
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

    /// The class of a token, or `None` if the lexer reports an error on it, which the scanner
    /// rejects.
    fn class(&self, index: usize) -> Option<TokenClass> {
        if self.error.iter().any(|error| error.token as usize == index) {
            return None;
        }
        let kind = self.kind(index);
        Some(match kind {
            _ if kind.is_keyword() => TokenClass::Keyword,
            SyntaxKind::IDENT => TokenClass::Identifier,
            SyntaxKind::STRING
            | SyntaxKind::ESC_STRING
            | SyntaxKind::BIT_STRING
            | SyntaxKind::BYTE_STRING
            | SyntaxKind::DOLLAR_QUOTED_STRING => TokenClass::String,
            SyntaxKind::INT_NUMBER | SyntaxKind::FLOAT_NUMBER => TokenClass::Number,
            // The lexer reads a `$` without a number as a parameter, the scanner as the character,
            // which no statement Postgres accepts has.
            SyntaxKind::POSITIONAL_PARAM if self.text(index) != "$" => TokenClass::Parameter,
            SyntaxKind::COMMENT => TokenClass::Comment,
            _ => TokenClass::Operator,
        })
    }

    /// Where the tokens first differ from those of Postgres' scanner (`pgls_query::scan`) in
    /// their range or their [`TokenClass`], or `None` if they agree, or why the text isn't
    /// compared. Whitespace isn't compared. The named parameters `@name` and `$name` are compared
    /// as their prefix and their name, which the scanner reads as an operator and a word. Of a
    /// text with a NUL, the text before it is compared.
    pub fn scanner_difference(&self) -> Result<Option<TextSize>, Uncompared> {
        if let Some(nul) = self.text.find('\0') {
            return Lexer::file(&self.text[..nul]).lex().scanner_difference();
        }
        if let Some(uncompared) = self.uncompared() {
            return Err(uncompared);
        }
        let sql = self.text;
        let scanned = pgls_query::scan(sql).map_err(|_| Uncompared::Rejected)?;
        let compared = |(range, _): &(TextRange, _)| !sql[*range].trim().is_empty();
        let scanner = scanned
            .tokens
            .iter()
            .filter_map(|token| Some((token.range()?, Some(TokenClass::scanned(token)))))
            .filter(compared);
        let mut lexer = (0..self.len())
            .flat_map(|index| {
                let range = self.range(index);
                if self.kind(index) == SyntaxKind::NAMED_PARAM {
                    let name = TextRange::new(range.start() + TextSize::of('@'), range.end());
                    let after = sql.get(usize::from(name.end())..).unwrap_or_default();
                    [
                        Some((
                            TextRange::new(range.start(), name.start()),
                            Some(TokenClass::Operator),
                        )),
                        Some((name, Some(TokenClass::word(&sql[name], after)))),
                    ]
                } else {
                    [Some((range, self.class(index))), None]
                }
            })
            .flatten()
            .filter(compared);
        for scanner in scanner {
            match lexer.next() {
                Some(lexer) if lexer == scanner => {}
                Some((lexer, _)) => return Ok(Some(lexer.start().min(scanner.0.start()))),
                None => return Ok(Some(scanner.0.start())),
            }
        }
        Ok(lexer.next().map(|(lexer, _)| lexer.start()))
    }
}
