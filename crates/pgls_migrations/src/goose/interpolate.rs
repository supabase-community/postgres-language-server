//! The expansions that goose's `ENVSUB` replaces, read like goose does with [interpolate]. A
//! port of its parser, which follows this grammar:
//!
//! ```text
//! Expression = { Text | Expansion }
//! Text       = { "\\" | "\$" | "$$" | "$(" | all characters except "$" }
//! Expansion  = "$" ( Identifier | Brace )
//! Brace      = "{" Identifier [ Operation ] "}"
//! Operation  = ":-" Expression | "-" Expression | "?" Expression | ":" number [ ":" number ]
//! Identifier = letter { letter | digit | "_" }
//! ```
//!
//! An expression in a brace ends at the first `}`, so a `{` in a default is text.
//!
//! [interpolate]: https://github.com/mfridman/interpolate/blob/v0.0.2/parser.go

use std::ops::Range;

/// An expansion, like `$NAME`, `${NAME}` or `${NAME:-default}`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Expansion<'a> {
    /// The byte range of the expansion in its line.
    pub(crate) range: Range<usize>,
    /// The name of its variable.
    pub(crate) name: &'a str,
}

/// The expansions of a line, without those in the defaults of other expansions, or `None` if
/// interpolate rejects the line. goose fails on such a line. See
/// https://github.com/mfridman/interpolate/blob/v0.0.2/parser.go#L57
pub(crate) fn expansions(line: &str) -> Option<Vec<Expansion<'_>>> {
    Parser {
        input: line,
        pos: 0,
    }
    .expressions()
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn scan_until(&mut self, stop: impl Fn(char) -> bool) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek().filter(|c| !stop(*c)) {
            self.pos += c.len_utf8();
        }
        &self.input[start..self.pos]
    }

    /// The expression up to the end of the line, with the ones in its braces. It counts the open
    /// braces instead of recursing into them, since a line can nest them without a limit.
    fn expressions(&mut self) -> Option<Vec<Expansion<'a>>> {
        let mut expansions = Vec::new();
        // The braces whose expression isn't closed yet, and the start and name of the outermost.
        let mut open_braces = 0_usize;
        let mut outermost = (0, "");
        while let Some(c) = self.peek() {
            if open_braces > 0 && c == '}' {
                self.next();
                open_braces -= 1;
                if open_braces == 0 {
                    let (start, name) = outermost;
                    expansions.push(Expansion {
                        range: start..self.pos,
                        name,
                    });
                }
                continue;
            }
            // The escapes, and `$(`, which is left to the shell.
            if ["\\\\", "\\$", "$$", "$("]
                .iter()
                .any(|text| self.rest().starts_with(text))
            {
                self.pos += 2;
                continue;
            }
            // A `$` that isn't the last character starts an expansion.
            if c == '$' && self.pos < self.input.len() - 1 {
                let start = self.pos;
                let (name, opens_expression) = self.expansion()?;
                if opens_expression {
                    if open_braces == 0 {
                        outermost = (start, name);
                    }
                    open_braces += 1;
                } else if open_braces == 0 {
                    expansions.push(Expansion {
                        range: start..self.pos,
                        name,
                    });
                }
                continue;
            }
            self.next();
            self.scan_until(|c| c == '$' || c == '\\' || (open_braces > 0 && c == '}'));
        }
        (open_braces == 0).then_some(expansions)
    }

    /// An expansion, returning the name of its variable and whether it stopped at the start of
    /// the expression in its brace.
    fn expansion(&mut self) -> Option<(&'a str, bool)> {
        self.next();
        if self.peek() == Some('{') {
            self.brace()
        } else {
            Some((self.identifier()?, false))
        }
    }

    /// See https://github.com/mfridman/interpolate/blob/v0.0.2/parser.go#L128
    fn brace(&mut self) -> Option<(&'a str, bool)> {
        self.next();
        let name = self.identifier()?;
        match self.next()? {
            '}' => return Some((name, false)),
            ':' if self.peek() == Some('-') => {
                self.next();
                return Some((name, true));
            }
            '-' | '?' => return Some((name, true)),
            // A substring, `${NAME:offset}` or `${NAME:offset:length}`.
            ':' => {
                number(self.scan_until(|c| c == ':' || c == '}'))?;
                if self.peek() == Some(':') {
                    self.next();
                    number(self.scan_until(|c| c == '}'))?;
                }
            }
            _ => return None,
        }
        (self.next()? == '}').then_some((name, false))
    }

    fn identifier(&mut self) -> Option<&'a str> {
        self.peek().filter(|c| c.is_alphabetic())?;
        Some(self.scan_until(|c| !c.is_alphabetic() && !c.is_numeric() && c != '_'))
    }
}

/// A number like Go's `strconv.Atoi` reads it, after trimming whitespace.
fn number(text: &str) -> Option<i64> {
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::expansions;

    fn names(line: &str) -> Option<Vec<(&str, &str)>> {
        expansions(line).map(|expansions| {
            expansions
                .into_iter()
                .map(|expansion| (&line[expansion.range], expansion.name))
                .collect()
        })
    }

    /// The expected results are what interpolate v0.0.2 returns for these lines.
    #[test]
    fn follows_interpolate() {
        assert_eq!(
            names("create schema ${SCHEMA:-app{test};"),
            Some(vec![("${SCHEMA:-app{test}", "SCHEMA")])
        );
        assert_eq!(
            names("select ${A:-${B}}, ${C:-x}y}, ${D-}, ${E?msg}, ${F:1:2}, ${G: 1 }"),
            Some(vec![
                ("${A:-${B}}", "A"),
                ("${C:-x}", "C"),
                ("${D-}", "D"),
                ("${E?msg}", "E"),
                ("${F:1:2}", "F"),
                ("${G: 1 }", "G"),
            ])
        );
        assert_eq!(
            names("create table ${PREFIX}_events, app_$PREFIX, \"${SCHEMA}\""),
            Some(vec![
                ("${PREFIX}", "PREFIX"),
                ("$PREFIX", "PREFIX"),
                ("${SCHEMA}", "SCHEMA"),
            ])
        );
        // Escapes, a shell expansion, and a `$` at the end of the line are text.
        assert_eq!(
            names(r"select '$$', \${A}, \\, $(B), $C1_é$"),
            Some(vec![("$C1_é", "C1_é")])
        );
        // goose fails on these lines.
        for line in [
            "select ${A:?};",
            "select $1;",
            "select $A$ x;",
            "select ${ A};",
            "select ${A",
            "select ${A:-x",
            "select ${A:x}",
        ] {
            assert_eq!(names(line), None, "{line}");
        }
    }

    /// 100,000 nested braces overflowed the stack of a worker.
    #[test]
    fn deeply_nested_defaults() {
        const DEPTH: usize = 200_000;
        let closed = format!("{}{}", "${A:-".repeat(DEPTH), "}".repeat(DEPTH));
        assert_eq!(names(&closed), Some(vec![(closed.as_str(), "A")]));
        assert_eq!(names(&closed[..closed.len() - 1]), None);
    }
}
