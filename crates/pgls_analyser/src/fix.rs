//! Helpers to compute the edits of rule fixes from the tokens of a statement.

use pgls_line_index::LineBreak;
use pgls_query::Identifier;
use pgls_query::protobuf::{KeywordKind, ScanToken, Token};
use pgls_text_size::{TextRange, TextSize};

use crate::{LinterRule, LinterRuleContext, RuleFix};

/// The tokens of a statement, with offsets relative to the statement. Comments are not tokens,
/// so the token after `timestamp` in `timestamp /* local */ without time zone` is `without`.
#[derive(Clone, Copy)]
pub struct StatementTokens<'a> {
    sql: &'a str,
    tokens: &'a [ScanToken],
    comments: &'a [ScanToken],
}

impl<'a> StatementTokens<'a> {
    pub(crate) fn new(sql: &'a str, tokens: &'a [ScanToken], comments: &'a [ScanToken]) -> Self {
        Self {
            sql,
            tokens,
            comments,
        }
    }

    /// The range of the token at `index`.
    pub fn range(&self, index: usize) -> TextRange {
        let Some(range) = self.tokens.get(index).and_then(ScanToken::range) else {
            // Callers pass indices of tokens they found. An empty range at the end keeps a fix
            // from touching the statement, and the fix is checked before it's offered.
            debug_assert!(false, "token {index} of {}", self.tokens.len());
            return TextRange::empty(TextSize::of(self.sql));
        };
        range
    }

    /// The text of the token at `index`.
    pub fn text(&self, index: usize) -> &'a str {
        &self.sql[self.range(index)]
    }

    pub fn kind(&self, index: usize) -> Option<Token> {
        self.tokens.get(index).map(ScanToken::token)
    }

    /// The first token of the given kind that is not inside parentheses.
    pub fn find(&self, kind: Token) -> Option<usize> {
        self.find_any(&[kind])
    }

    /// The first token of any of the given kinds that is not inside parentheses.
    pub fn find_any(&self, kinds: &[Token]) -> Option<usize> {
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate() {
            match token.token() {
                Token::Ascii40 => depth += 1,
                Token::Ascii41 => depth = depth.saturating_sub(1),
                kind if depth == 0 && kinds.contains(&kind) => return Some(index),
                _ => {}
            }
        }
        None
    }

    /// The token that starts at `offset`, e.g. at the location of a node.
    pub fn at(&self, offset: i32) -> Option<usize> {
        self.tokens.iter().position(|token| token.start == offset)
    }

    /// The range of the token that starts at `offset`, e.g. the name at the location of a node.
    pub fn range_at(&self, offset: i32) -> Option<TextRange> {
        Some(self.range(self.at(offset)?))
    }

    /// The range of the name after the first `FUNCTION` or `PROCEDURE` keyword, e.g. `app.f` in
    /// `CREATE FUNCTION app.f(a int)`: its tokens up to the `(` of the parameters.
    pub fn function_name(&self) -> Option<TextRange> {
        let keyword = self.find_any(&[Token::Function, Token::Procedure])?;
        let open = (keyword + 1..self.tokens.len())
            .find(|&index| self.kind(index) == Some(Token::Ascii40))?;
        let last = open.checked_sub(1).filter(|&last| last > keyword)?;
        Some(self.range(keyword + 1).cover(self.range(last)))
    }

    /// The range of the identifier `name` at `offset` or in the token after it, e.g. the name of
    /// a function parameter, whose location is that of its mode in `OUT a int` and `IN OUT a int`.
    pub fn name_at(&self, offset: i32, name: &str) -> Option<TextRange> {
        let mut index = self.at(offset)?;
        if self.kind(index) == Some(Token::InP) && self.kind(index + 1) == Some(Token::OutP) {
            index += 1;
        }
        (index..=index + 1)
            .filter(|&index| index < self.tokens.len())
            .find(|&index| Identifier::new(self.text(index)).name() == name)
            .map(|index| self.range(index))
    }

    /// The closing parenthesis that matches the opening one at `open`.
    pub fn closing_paren(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate().skip(open) {
            match token.token() {
                Token::Ascii40 => depth += 1,
                Token::Ascii41 => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The last token of the element that starts at `start`: everything up to the next `,` or
    /// `;` that is not inside parentheses or brackets, e.g. a constraint in `ALTER TABLE`.
    pub fn element_end(&self, start: usize) -> usize {
        let mut depth = 0usize;
        let mut last = start;
        for (index, token) in self.tokens.iter().enumerate().skip(start) {
            match token.token() {
                Token::Ascii40 | Token::Ascii91 => depth += 1,
                Token::Ascii41 if depth == 0 => break,
                Token::Ascii41 | Token::Ascii93 => depth = depth.saturating_sub(1),
                Token::Ascii44 | Token::Ascii59 if depth == 0 => break,
                _ => {}
            }
            last = index;
        }
        last
    }

    /// The ranges of the comma-separated elements of the tokens from `start` up to `end`,
    /// exclusive, e.g. the names of a column list. Commas inside parentheses or brackets, like
    /// those of `ARRAY[1, 2]`, don't separate elements. `None` if an element is empty, which the
    /// parser rejects.
    pub fn list_elements(&self, start: usize, end: usize) -> Option<Vec<TextRange>> {
        let mut elements = Vec::new();
        let mut element: Option<TextRange> = None;
        let mut depth = 0usize;
        for index in start..end {
            match self.kind(index)? {
                Token::Ascii44 if depth == 0 => elements.push(element.take()?),
                kind => {
                    match kind {
                        Token::Ascii40 | Token::Ascii91 => depth += 1,
                        Token::Ascii41 | Token::Ascii93 => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    let range = self.range(index);
                    element = Some(element.map_or(range, |element| element.cover(range)));
                }
            }
        }
        elements.push(element?);
        Some(elements)
    }

    /// The words of the type name that starts at the token `start`, e.g. `pg_catalog.varchar`,
    /// `character varying` or `national character`: the index of the last token before the
    /// type modifiers, the time zone of `timestamp`, or whatever follows the type. The words are
    /// the ones the spans of diagnostics end at, see [`pgls_resolve::Tokens::type_words_end`].
    pub fn type_name_end(&self, start: usize) -> usize {
        let start_offset = usize::from(self.range(start).start());
        pgls_resolve::Tokens::from_scan(self.sql, self.tokens)
            .type_words_end(start_offset)
            .and_then(|end| {
                (start..self.tokens.len())
                    .find(|&index| usize::from(self.range(index).end()) == end)
            })
            .unwrap_or(start)
    }

    /// The type modifiers right after the token `index`, e.g. `(255)`: the indexes of the
    /// opening and closing parentheses.
    pub fn type_modifiers(&self, index: usize) -> Option<(usize, usize)> {
        let open = index + 1;
        if self.kind(open)? != Token::Ascii40 {
            return None;
        }
        Some((open, self.closing_paren(open)?))
    }

    /// The ranges of the keyword pairs `first second` that are not inside parentheses, e.g. the
    /// `DROP DEFAULT` of each command of an `ALTER TABLE`.
    pub fn keyword_pairs(&self, first: Token, second: Token) -> Vec<TextRange> {
        let mut depth = 0usize;
        let mut pairs = Vec::new();
        for (index, token) in self.tokens.iter().enumerate() {
            match token.token() {
                Token::Ascii40 => depth += 1,
                Token::Ascii41 => depth = depth.saturating_sub(1),
                kind if depth == 0 && kind == first && self.kind(index + 1) == Some(second) => {
                    pairs.push(self.range(index).cover(self.range(index + 1)));
                }
                _ => {}
            }
        }
        pairs
    }

    /// A fix that inserts the keywords ` <text>` after the token at `index`, in the case of that
    /// token if it is a keyword, or else of the statement's first keyword.
    pub fn insert_after(&self, index: usize, message: &str, text: &str) -> RuleFix {
        let is_keyword = |index: usize| {
            self.tokens
                .get(index)
                .is_some_and(|token| token.keyword_kind() != KeywordKind::NoKeyword)
        };
        let like = Some(index)
            .filter(|index| is_keyword(*index))
            .or_else(|| (0..self.tokens.len()).find(|index| is_keyword(*index)))
            .map_or("", |index| self.text(index));
        RuleFix::new(message).insert(
            self.range(index).end(),
            format!(" {}", in_case_of(text, like)),
        )
    }

    /// A fix that inserts the keywords ` <text>` after the first of the `keywords` that is not
    /// inside parentheses, like [`Self::insert_after`].
    pub fn insert_after_keyword(
        &self,
        keywords: &[Token],
        message: &str,
        text: &str,
    ) -> Option<RuleFix> {
        Some(self.insert_after(self.find_any(keywords)?, message, text))
    }

    /// A fix that replaces the token at `index` with `text`, in the case of the token, e.g.
    /// `TIMESTAMP` with `TIMESTAMPTZ`.
    pub fn replace(&self, index: usize, message: &str, text: &str) -> RuleFix {
        RuleFix::new(message).replace(self.range(index), in_case_of(text, self.text(index)))
    }

    /// Replaces the text in `range` with `text`, but keeps the comments in it, e.g. to replace
    /// `varchar /* name */ (255)` with `text /* name */`. A `--` comment ends at the end of its
    /// line, so it keeps a line break after it, the one that ends it in the source (e.g. `\r\n`).
    /// Otherwise it would comment out the rest of the line, e.g. a `NOT NULL` after the replaced
    /// type.
    pub fn replace_keeping_comments(&self, fix: RuleFix, range: TextRange, text: &str) -> RuleFix {
        let mut replacement = text.to_string();
        for comment in self.comments {
            let Some(comment_range) = comment.range() else {
                continue;
            };
            if range.contains_range(comment_range) {
                replacement.push(' ');
                replacement.push_str(self.sql[comment_range].trim_end());
                if comment.token() == Token::SqlComment {
                    // `\n` if the comment ends the input.
                    let line_break =
                        LineBreak::at_start_of(&self.sql[usize::from(comment_range.end())..]);
                    replacement.push_str(line_break.unwrap_or(LineBreak::Lf).as_str());
                }
            }
        }
        fix.replace(range, replacement)
    }
}

/// `text` in uppercase if `like` is, and in lowercase otherwise.
pub(crate) fn in_case_of(text: &str, like: &str) -> String {
    if like.chars().any(|c| c.is_ascii_uppercase()) && !like.chars().any(|c| c.is_ascii_lowercase())
    {
        text.to_uppercase()
    } else {
        text.to_lowercase()
    }
}

/// A fix that inserts `CONCURRENTLY` after the first of the `keywords`, for a statement that
/// Postgres can't run in a transaction block. There is none in a transaction block. If we only
/// assume that the statement runs outside of one, because we don't know the migration tool, the
/// fix is unsafe.
pub(crate) fn add_concurrently<R: LinterRule + 'static>(
    ctx: &LinterRuleContext<R>,
    keywords: &[Token],
) -> Option<RuleFix> {
    if ctx.in_transaction() {
        return None;
    }
    let fix = ctx
        .tokens()?
        .insert_after_keyword(keywords, "Add CONCURRENTLY", "CONCURRENTLY")?;
    Some(if ctx.knows_transaction() {
        fix
    } else {
        fix.unsafe_fix()
    })
}

#[cfg(test)]
mod tests {
    use pgls_query::protobuf::Token;
    use pgls_text_size::{TextRange, TextSize};

    use super::StatementTokens;
    use crate::RuleFix;

    /// Replaces `varchar ... (10)` in `sql` with `text`, keeping the comments in it.
    fn replace_type(sql: &str) -> String {
        let scan = pgls_query::scan(sql).unwrap();
        let (tokens, comments): (Vec<_>, Vec<_>) = scan
            .tokens
            .into_iter()
            .partition(|token| !matches!(token.token(), Token::SqlComment | Token::CComment));
        let tokens = StatementTokens::new(sql, &tokens, &comments);
        let start = sql.find("varchar").unwrap();
        let end = sql.find("(10)").unwrap() + "(10)".len();
        let range = TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32));
        tokens
            .replace_keeping_comments(RuleFix::new(""), range, "text")
            .apply(sql)
            .unwrap()
    }

    #[test]
    fn a_kept_line_comment_keeps_the_line_break_of_the_source() {
        assert_eq!(
            replace_type("create table t (name varchar -- length\n(10) not null);"),
            "create table t (name text -- length\n not null);"
        );
        assert_eq!(
            replace_type("create table t (\r\n  name varchar -- length  \r\n(10) not null\r\n);"),
            "create table t (\r\n  name text -- length\r\n not null\r\n);"
        );
        assert_eq!(
            replace_type("create table t (name varchar -- length\r(10) not null);"),
            "create table t (name text -- length\r not null);"
        );
    }
}
