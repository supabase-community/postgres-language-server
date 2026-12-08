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
