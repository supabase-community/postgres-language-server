use std::collections::HashMap;

use pgls_query::Whitespace;
use pgls_query::protobuf::{ScanToken, Token};

/// The text of a statement and its tokens, scanned once per formatting pass. Comment attachment
/// and the truncated identifiers read the same tokens.
pub(crate) struct Source<'a> {
    pub sql: &'a str,
    /// libpg_query's tokens of `sql`, comments included, in source order.
    pub tokens: Vec<ScanToken>,
}

impl<'a> Source<'a> {
    /// Scans `sql`. Text libpg_query can't scan has no tokens, so it has no comments and no
    /// truncated identifiers.
    pub(crate) fn scan(sql: &'a str) -> Self {
        let tokens = pgls_query::scan(sql)
            .map(|scan| scan.tokens)
            .unwrap_or_default();
        Self { sql, tokens }
    }

    /// Where the statement ends: the end of its last token, and the start of the `;` after it, or
    /// the end of `sql` when there is none. Comments between the two end the statement.
    pub(crate) fn statement_end(&self) -> Option<(usize, usize)> {
        let is_terminator = |token: &ScanToken| Token::try_from(token.token) == Ok(Token::Ascii59);
        let last = self.tokens.iter().rposition(|token| {
            !is_terminator(token)
                && !matches!(
                    Token::try_from(token.token),
                    Ok(Token::SqlComment | Token::CComment)
                )
        })?;
        let last_token_end = usize::from(self.tokens.get(last)?.range()?.end());
        let terminator_start = self
            .tokens
            .iter()
            .skip(last + 1)
            .find(|token| is_terminator(token))
            .and_then(ScanToken::range)
            .map_or(self.sql.len(), |range| usize::from(range.start()));
        Some((last_token_end, terminator_start))
    }

    /// The start of the `[` that each `]` closes, by the end of the `]`.
    pub(crate) fn bracket_starts(&self) -> HashMap<usize, usize> {
        let mut open = Vec::new();
        let mut starts = HashMap::new();
        for token in &self.tokens {
            let Some(range) = token.range() else {
                continue;
            };
            match Token::try_from(token.token) {
                Ok(Token::Ascii91) => open.push(usize::from(range.start())),
                Ok(Token::Ascii93) => {
                    if let Some(start) = open.pop() {
                        starts.insert(usize::from(range.end()), start);
                    }
                }
                _ => {}
            }
        }
        starts
    }

    /// The start of the brackets that end at `end`, or of the first ones when several follow each
    /// other, as in `a[1][2]`. `None` when no brackets end there. `bracket_starts` is
    /// [`Self::bracket_starts`]. Takes O(brackets that follow each other).
    pub(crate) fn subscripts_start(
        &self,
        end: usize,
        bracket_starts: &HashMap<usize, usize>,
    ) -> Option<usize> {
        let mut start = *bracket_starts.get(&end)?;
        // Ends: each step goes to brackets before `start`.
        while let Some(before) = self.sql.get(..start)
            && let Some(previous) =
                bracket_starts.get(&before.trim_end_matches(Whitespace::CHARS).len())
        {
            start = *previous;
        }
        Some(start)
    }

    /// How many string constants of `sql` are empty, like `''`, `E''` or `$$$$`.
    pub(crate) fn empty_string_count(&self) -> usize {
        self.tokens
            .iter()
            .filter(|token| {
                matches!(
                    Token::try_from(token.token),
                    Ok(Token::Sconst | Token::Usconst)
                )
            })
            .filter_map(|token| token.text(self.sql))
            .filter(|text| {
                let quoted = text
                    .strip_prefix(['E', 'e'])
                    .or_else(|| text.strip_prefix("U&").or_else(|| text.strip_prefix("u&")))
                    .unwrap_or(text);
                // A dollar-quoted string can't contain its tag, so one that is twice its tag long
                // is the tag twice.
                let dollar_tag_len = text
                    .strip_prefix('$')
                    .and_then(|rest| rest.find('$'))
                    .map(|end| end + 2);
                quoted == "''" || dollar_tag_len.is_some_and(|len| text.len() == 2 * len)
            })
            .count()
    }
}
