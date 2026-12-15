/// A character class of Postgres' scanner, or of psql's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharClass {
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L332
    /// `ident_start [A-Za-z\200-\377_]`
    IdentStart,
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L333
    /// `ident_cont [A-Za-z\200-\377_0-9\$]`
    IdentCont,
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L209
    /// `non_newline_space [ \t\f\v]`
    ///
    /// With [`CharClass::Newline`], the set of `pgls_query::Whitespace::CHARS`. The scanner needs
    /// them apart, since a newline ends a `--` comment and a psql meta-command and is a token of
    /// its own, and as a `match`, which it asks for every character of a run of spaces.
    NonNewlineSpace,
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L210
    /// `newline [\n\r]`
    Newline,
    /// The characters of operators.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L367
    /// `` op_chars [\~\!\@\#\^\&\|\`\?\+\-\*\/\%\<\>\=] ``
    OpChar,
    /// The characters that are a token of their own, unless they're in a longer operator.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L366
    /// `self [,()\[\].;\:\+\-\*\/\%\^\<\>\=]`
    SelfChar,
    /// The characters of a psql variable's name.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L372
    /// `variable_char [A-Za-z\200-\377_0-9]`
    VariableChar,
}

impl CharClass {
    /// Whether `c` is in the class. `\200-\377` in a class are bytes, so every non-ASCII
    /// character is in a class that has them: all bytes of its UTF-8 encoding are in that range.
    #[inline]
    pub fn contains(self, c: char) -> bool {
        match self {
            CharClass::IdentStart => matches!(c, 'a'..='z' | 'A'..='Z' | '_') || !c.is_ascii(),
            CharClass::IdentCont => {
                CharClass::IdentStart.contains(c) || matches!(c, '0'..='9' | '$')
            }
            CharClass::NonNewlineSpace => matches!(c, ' ' | '\t' | '\u{000C}' | '\u{000B}'),
            CharClass::Newline => matches!(c, '\n' | '\r'),
            // A `match`, not a string search: the tokenizer asks for every operator character.
            CharClass::OpChar => matches!(
                c,
                '~' | '!'
                    | '@'
                    | '#'
                    | '^'
                    | '&'
                    | '|'
                    | '`'
                    | '?'
                    | '+'
                    | '-'
                    | '*'
                    | '/'
                    | '%'
                    | '<'
                    | '>'
                    | '='
            ),
            CharClass::SelfChar => ",()[].;:+-*/%^<>=".contains(c),
            CharClass::VariableChar => CharClass::IdentStart.contains(c) || c.is_ascii_digit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use pgls_query::Whitespace;

    use super::CharClass;

    #[test]
    fn spaces_and_newlines_are_postgres_whitespace() {
        for c in '\0'..=char::MAX {
            assert_eq!(
                CharClass::NonNewlineSpace.contains(c) || CharClass::Newline.contains(c),
                Whitespace::CHARS.contains(&c),
                "{c:?}"
            );
        }
    }
}
