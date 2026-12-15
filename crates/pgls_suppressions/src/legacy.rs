//! Suppression comments in the forms that 1.0 removed, for `postgres-language-server migrate`.

use pgls_lexer::{Lexer, SyntaxKind};
use pgls_line_index::LineIndex;
use pgls_text_edit::RangeEdit;
use pgls_text_size::{TextRange, TextSize};

use crate::suppression::{Suppression, SuppressionKind};

/// A suppression comment in a form that 1.0 removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacySuppression {
    /// A `pgt-ignore` tag or a removed rule name, with the edit to its replacement.
    Rewrite(RangeEdit),
    /// A comment that suppresses `plpgsql_check`. The rule that reports the finding replaces it,
    /// which only the user knows.
    PlpgsqlCheck(TextRange),
}

impl LegacySuppression {
    /// The legacy suppression comments of `sql`, in order: the comments of the lexer that are
    /// suppressions, also in dollar-quoted strings like PL/pgSQL bodies. Like for the
    /// suppressions themselves, a comment counts only at the start of its line. The edits don't
    /// overlap, so applying them all rewrites every comment.
    ///
    /// Cost: one pass of the lexer over `sql`, and one over each dollar-quoted string in it.
    pub fn find_all(sql: &str) -> Vec<Self> {
        let line_index = LineIndex::new(sql);
        let mut found = Vec::new();
        let lexed = pgls_lexer::Lexer::file(sql).lex();
        for index in 0..lexed.len() {
            let range = lexed.range(index);
            match lexed.kind(index) {
                SyntaxKind::COMMENT => {
                    Self::push_comment(sql, &line_index, range, &mut found);
                }
                // The body of a function. Its own dollar-quoted strings are rare enough to not be
                // searched as well.
                SyntaxKind::DOLLAR_QUOTED_STRING => {
                    let text = lexed.text(index);
                    // `$tag$`, which also ends the string.
                    let Some(delimiter) = text
                        .get(1..)
                        .and_then(|rest| rest.find('$'))
                        .map(|end| end + 2)
                    else {
                        continue;
                    };
                    let (Some(body), Ok(delimiter_size)) = (
                        text.get(delimiter..text.len().saturating_sub(delimiter)),
                        TextSize::try_from(delimiter),
                    ) else {
                        continue;
                    };
                    let body_start = range.start() + delimiter_size;
                    // A string holds no COPY data.
                    let body_lexed = Lexer::without_copy_data(body).lex();
                    for body_index in 0..body_lexed.len() {
                        if body_lexed.kind(body_index) == SyntaxKind::COMMENT {
                            let comment = body_lexed.range(body_index) + body_start;
                            Self::push_comment(sql, &line_index, comment, &mut found);
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// Adds what the comment at `range` of `sql` has in removed forms to `found`.
    fn push_comment(sql: &str, line_index: &LineIndex, range: TextRange, found: &mut Vec<Self>) {
        let text = |range: TextRange| sql.get(std::ops::Range::<usize>::from(range));
        let starts_line = line_index
            .line_col(range.start())
            .and_then(|line_col| line_index.line_starts().get(line_col.line as usize))
            .and_then(|&line_start| text(TextRange::new(line_start, range.start())))
            .is_some_and(|before| before.trim().is_empty());
        let Some(comment) = text(range) else {
            return;
        };
        if !starts_line || Suppression::comment_on(comment).is_none() {
            return;
        }
        // `-- <tag> <specifier>[: explanation]`, see `Suppression::from_line`.
        let words = comment
            .split(':')
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|word| {
                // `word` is a part of `comment`.
                let offset = word.as_ptr() as usize - comment.as_ptr() as usize;
                let start = range.start() + TextSize::try_from(offset).ok()?;
                Some((word, TextRange::at(start, TextSize::of(word))))
            });
        for (index, (word, word_range)) in words.enumerate().skip(1).take(2) {
            if index == 1 {
                if let Some(replacement) = SuppressionKind::replacement_of_removed_tag(word) {
                    found.push(Self::Rewrite(RangeEdit::new(word_range, replacement)));
                }
            } else if word == "plpgsql_check" {
                found.push(Self::PlpgsqlCheck(range));
            } else if let Some(replacement) = pgls_analyser::replacement_of_removed_id(word) {
                found.push(Self::Rewrite(RangeEdit::new(word_range, replacement)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pgls_text_edit::RangeEdit;
    use pgls_text_size::TextSize;

    use super::LegacySuppression;

    fn migrate(sql: &str) -> String {
        let edits: Vec<RangeEdit> = LegacySuppression::find_all(sql)
            .into_iter()
            .filter_map(|found| match found {
                LegacySuppression::Rewrite(edit) => Some(edit),
                LegacySuppression::PlpgsqlCheck(_) => None,
            })
            .collect();
        RangeEdit::apply_all(sql, TextSize::from(0), &edits).unwrap()
    }

    #[test]
    fn rewrites_tags_and_rule_names() {
        let sql = "-- pgt-ignore-all lint/safety\n\
                   -- pgt-ignore lint/safety/banDropColumn: reason\n\
                   alter table t drop column c;\n\
                   \t-- pgls-ignore safety/preferBigintOverInt\n\
                   create table u (id int);\n\
                   -- pgt-ignore-start concurrentRefreshMatviewLock\n\
                   refresh materialized view v;\n\
                   -- pgt-ignore-end concurrentRefreshMatviewLock\n";
        let migrated = migrate(sql);
        assert_eq!(
            migrated,
            "-- pgls-ignore-all lint\n\
             -- pgls-ignore banDropColumn: reason\n\
             alter table t drop column c;\n\
             \t-- pgls-ignore preferBigInt\n\
             create table u (id int);\n\
             -- pgls-ignore-start requireConcurrentRefreshMatview\n\
             refresh materialized view v;\n\
             -- pgls-ignore-end requireConcurrentRefreshMatview\n"
        );
        assert!(LegacySuppression::find_all(&migrated).is_empty());
    }

    #[test]
    fn rewrites_comments_in_function_bodies() {
        let sql = "create function f() returns void as $body$\nbegin\n  -- pgt-ignore lint/safety\n  perform 1;\nend;\n$body$ language plpgsql;\n";
        assert_eq!(
            migrate(sql),
            "create function f() returns void as $body$\nbegin\n  -- pgls-ignore lint\n  perform 1;\nend;\n$body$ language plpgsql;\n"
        );
    }

    /// A body holds no COPY data, so its comments after a `COPY … FROM STDIN` are found, also
    /// before a `\.` line in a string.
    #[test]
    fn rewrites_comments_after_a_copy_in_function_bodies() {
        let sql = "create function f() returns void as $$\nbegin\n  null;\n  copy t from stdin;\n  -- pgt-ignore lint/safety\n  perform '\n\\.\n';\nend;\n$$ language plpgsql;\n";
        assert_eq!(
            migrate(sql),
            "create function f() returns void as $$\nbegin\n  null;\n  copy t from stdin;\n  -- pgls-ignore lint\n  perform '\n\\.\n';\nend;\n$$ language plpgsql;\n"
        );
    }

    /// Only a comment at the start of its line is a suppression, and a string never is.
    #[test]
    fn ignores_other_comments_and_strings() {
        let sql = "select 1; -- pgt-ignore lint\nselect '-- pgt-ignore lint';\n/* pgt-ignore lint */\n-- pgls-ignore banDropColumn\n";
        assert!(LegacySuppression::find_all(sql).is_empty());
    }

    #[test]
    fn reports_plpgsql_check() {
        let sql = "-- pgt-ignore plpgsql_check\nselect 1;\n";
        let found = LegacySuppression::find_all(sql);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            matches!(found[1], LegacySuppression::PlpgsqlCheck(range) if &sql[range] == "-- pgt-ignore plpgsql_check")
        );
        assert_eq!(migrate(sql), "-- pgls-ignore plpgsql_check\nselect 1;\n");
    }
}
