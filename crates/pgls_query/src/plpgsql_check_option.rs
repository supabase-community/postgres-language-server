use crate::Identifier;

/// An in-comment option of [plpgsql_check](https://github.com/okbob/plpgsql_check) in a
/// PL/pgSQL body, like `extra_warnings = false` of
/// `-- @plpgsql_check_options: extra_warnings = false, relid = public.users`
/// ([`comment_options_parser`]): `name [=] value`, or `name` without a value.
///
/// [`comment_options_parser`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1624
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlCheckOption<'a> {
    pub name: &'a str,
    /// The first word of the value, like `false` or `public.users`. `None` without a value.
    pub value: Option<&'a str>,
    /// The text of the value, up to the `,` after it outside parentheses, like `numeric(10, 2)`
    /// or `"Public"."Users"`. Empty without a value.
    pub value_text: &'a str,
}

impl<'a> PlpgsqlCheckOption<'a> {
    /// The tag before the options of a line of a comment.
    pub const TAG: &'static str = "@plpgsql_check_options:";

    /// The options in `comment`, the text of a comment, from each tag up to the end of its line,
    /// like [`plpgsql_check_search_comment_options`]. Words that aren't options are read as
    /// options too; plpgsql_check would stop with an error on these.
    ///
    /// Cost: one scan of the comment.
    ///
    /// [`plpgsql_check_search_comment_options`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1858
    pub fn in_comment(comment: &'a str) -> impl Iterator<Item = Self> + 'a {
        comment.match_indices(Self::TAG).flat_map(|(start, _)| {
            let line = comment.get(start + Self::TAG.len()..).unwrap_or_default();
            let line = line.split('\n').next().unwrap_or_default();
            OptionWords { line, rest: line }.options()
        })
    }

    /// The value of a boolean option, `None` if it isn't one. An option without a value is
    /// `true` ([`get_boolean_comment_option`]).
    ///
    /// [`get_boolean_comment_option`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1344
    pub fn boolean(&self) -> Option<bool> {
        let Some(value) = self.value else {
            return Some(true);
        };
        if ["true", "yes", "t", "on"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
        {
            Some(true)
        } else if ["false", "no", "f", "off"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
        {
            Some(false)
        } else {
            None
        }
    }

    /// The names of the table that the option `relid`, the table of a trigger function's
    /// triggers, names, like `public` and `users` of `relid = public.users`, as Postgres splits
    /// them ([`get_table_comment_option`]). `None` for another option, and for a value that
    /// isn't a name, like a string or a number.
    ///
    /// [`get_table_comment_option`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/parser.c#L1503
    pub fn relid(&self) -> Option<Vec<String>> {
        let starts_a_name = self
            .value
            .and_then(|value| value.chars().next())
            .is_some_and(|c| c == '"' || c == '_' || c.is_alphabetic());
        if !self.name.eq_ignore_ascii_case("relid") || !starts_a_name {
            return None;
        }
        Identifier::split_names(self.value_text)
    }
}

/// The words of a line of in-comment options: names, numbers, quoted names and strings, and
/// single other characters, like `=` and `,`.
struct OptionWords<'a> {
    line: &'a str,
    rest: &'a str,
}

impl<'a> OptionWords<'a> {
    /// The options of the line, see [`PlpgsqlCheckOption`].
    fn options(mut self) -> impl Iterator<Item = PlpgsqlCheckOption<'a>> {
        std::iter::from_fn(move || {
            let name = self.next()?;
            let value_start = match self.peek() {
                Some("=") => {
                    self.next();
                    self.offset()
                }
                _ => self.offset(),
            };
            let value = match self.peek() {
                Some(",") | None => None,
                Some(_) => self.next(),
            };
            let value_end = self.skip_value().max(value_start);
            let value_text = self.line.get(value_start..value_end).unwrap_or_default();
            Some(PlpgsqlCheckOption {
                name,
                value,
                value_text: value_text.trim(),
            })
        })
    }

    /// The offset in the line of the rest of it.
    fn offset(&self) -> usize {
        self.line.len() - self.rest.len()
    }

    fn peek(&self) -> Option<&'a str> {
        Self {
            line: self.line,
            rest: self.rest,
        }
        .next()
    }

    /// Skips the rest of an option's value and the `,` after it, like the type of
    /// `anyelementtype = numeric(10, 2)`: up to the first `,` outside parentheses. Returns the
    /// offset in the line where the value ends.
    fn skip_value(&mut self) -> usize {
        let mut depth = 0usize;
        loop {
            let end = self.offset();
            match self.next() {
                Some("(") => depth += 1,
                Some(")") => depth = depth.saturating_sub(1),
                Some(",") if depth == 0 => return end,
                Some(_) => {}
                None => return end,
            }
        }
    }
}

impl<'a> Iterator for OptionWords<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_start();
        let mut chars = rest.char_indices();
        let (_, first) = chars.next()?;
        let len = match first {
            '"' | '\'' => chars
                .find(|(_, c)| *c == first)
                .map_or(rest.len(), |(i, c)| i + c.len_utf8()),
            c if c.is_alphanumeric() || c == '_' || c == '.' => chars
                .find(|(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.')))
                .map_or(rest.len(), |(i, _)| i),
            c => c.len_utf8(),
        };
        let (word, rest) = rest.split_at(len);
        self.rest = rest;
        Some(word)
    }
}

#[cfg(test)]
mod tests {
    use super::PlpgsqlCheckOption;

    fn options(comment: &str) -> Vec<(&str, Option<&str>, &str)> {
        PlpgsqlCheckOption::in_comment(comment)
            .map(|option| (option.name, option.value, option.value_text))
            .collect()
    }

    #[test]
    fn options_with_and_without_values() {
        assert_eq!(
            options(
                " @plpgsql_check_options: extra_warnings = false, other_warnings off, without_warnings"
            ),
            [
                ("extra_warnings", Some("false"), "false"),
                ("other_warnings", Some("off"), "off"),
                ("without_warnings", None, ""),
            ]
        );
        // Values up to the `,` outside parentheses, and only up to the end of the line.
        assert_eq!(
            options(
                "@plpgsql_check_options: anyelementtype = numeric(10, 2), relid = \"S\" . \"T\"\n all_warnings"
            ),
            [
                ("anyelementtype", Some("numeric"), "numeric(10, 2)"),
                ("relid", Some("\"S\""), "\"S\" . \"T\""),
            ]
        );
        assert_eq!(options("-- extra_warnings = false"), []);
    }

    #[test]
    fn relid_names_a_table() {
        let relid = |comment: &str| {
            PlpgsqlCheckOption::in_comment(comment)
                .filter_map(|option| option.relid())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            relid("@plpgsql_check_options: RELID = Public.\"Users\", extra_warnings = false"),
            [vec!["public".to_string(), "Users".to_string()]]
        );
        assert_eq!(
            relid("@plpgsql_check_options: relid users"),
            [vec!["users".to_string()]]
        );
        assert!(
            relid("@plpgsql_check_options: relid = 'users', relid = 1, relid, relid = a b")
                .is_empty()
        );
    }
}
