//! Formatting a file that psql runs changes nothing that psql does with it. Random files of `COPY`
//! with and without its data, statements, broken ones, strings, comments and meta-commands are
//! formatted, whole and in a range, and read by a model of psql before and after ([`Script`]): it
//! sends the same statements, and gets the same COPY data, byte for byte.
//!
//! The model follows psql's main loop, scanner and `\copy`, and asks libpg_query whether a
//! statement reads data, like psql asks the server. It shares no code with `pgls_lexer`, whose
//! idea of where COPY data starts and ends the formatter relies on.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::cell::Cell;

use pgls_pretty_print::NormalizedStatements;
use pgls_query::NodeEnum;
use pgls_templating::Template;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::testing::{TemplateFormat, psql_file};
use proptest::{prelude::*, test_runner::TestRunner};

/// The number of files, without `PROPTEST_CASES`.
const FILES_DEFAULT: u32 = 2000;

const FILE_PARTS_MAX: usize = 7;

/// What psql does with a file.
#[derive(Debug, Default, PartialEq)]
struct Script {
    actions: Vec<Action>,
    /// Sorted, since the printer may move a clause, and without the whitespace at the end of a
    /// `--` comment, which it trims.
    comments: Vec<String>,
}

#[derive(Debug, PartialEq)]
enum Action {
    /// A statement that parses.
    Statement(Box<NormalizedStatements>),
    /// The text of one that doesn't, without its comments.
    Broken(String),
    /// One that doesn't parse and that psql and the author read differently: one without a `;`
    /// before the next statement, with a meta-command in it, after which psql goes on with it, or
    /// with a COPY, whose rows psql reads as statements when the server refuses it. How psql reads
    /// the rest of the file says little then, so the script ends here.
    Derailed,
    MetaCommand(String),
    /// The rows after a `COPY … FROM STDIN`, up to and including the `\.` and a `\r` after it, or to the end of the file.
    CopyData(String),
}

/// What the text at the start of a line is in.
#[derive(Clone, PartialEq)]
enum Within {
    Statement,
    Quote {
        quote: char,
        backslash_escapes: bool,
    },
    DollarQuote(String),
    /// How deep the comment is nested, and its text so far.
    BlockComment(usize, String),
}

/// psql's reading of a file with `-f`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/bin/psql/mainloop.c
/// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l
struct Psql<'a> {
    lines: std::iter::Peekable<std::str::SplitInclusive<'a, char>>,
    /// The query buffer.
    query: String,
    /// Whether a meta-command came after its start, which doesn't end it.
    holds_meta_command: bool,
    actions_before_query: usize,
    derailed: bool,
    within: Within,
    paren_depth: usize,
    begin_depth: usize,
    /// The words of the statement so far, lower case.
    words: Vec<String>,
    script: Script,
}

impl Script {
    fn of(text: &str) -> Self {
        let mut psql = Psql {
            lines: text.split_inclusive('\n').peekable(),
            query: String::new(),
            holds_meta_command: false,
            actions_before_query: 0,
            derailed: false,
            within: Within::Statement,
            paren_depth: 0,
            begin_depth: 0,
            words: Vec::new(),
            script: Script::default(),
        };
        while !psql.derailed
            && let Some(line) = psql.lines.next()
        {
            psql.line(line);
        }
        if let Within::BlockComment(_, text) =
            std::mem::replace(&mut psql.within, Within::Statement)
        {
            psql.script.comments.push(text);
            // The server refuses the query for it.
            if !psql.query.trim().is_empty() {
                psql.query.truncate(psql.query.trim_end().len());
                psql.query.push_str(" /*");
            }
        }
        if !psql.derailed && !psql.query.trim().is_empty() {
            psql.send();
        }
        if psql.derailed {
            psql.script.comments.clear();
        }
        psql.script.comments.sort_unstable();
        psql.script
    }
}

fn is_word_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

/// Whether psql reads data after `statement`, as the server says.
fn reads_copy_data(statement: &str) -> bool {
    let root = pgls_query::parse(statement)
        .ok()
        .and_then(|parsed| parsed.into_root());
    matches!(root, Some(NodeEnum::CopyStmt(copy))
        if copy.is_from && !copy.is_program && copy.filename.is_empty())
}

impl Psql<'_> {
    fn send(&mut self) {
        let query = std::mem::take(&mut self.query);
        let holds_meta_command = std::mem::take(&mut self.holds_meta_command);
        self.paren_depth = 0;
        self.begin_depth = 0;
        let words = std::mem::take(&mut self.words);
        if let Some(statement) = NormalizedStatements::of(&query) {
            self.script
                .actions
                .push(Action::Statement(Box::new(statement)));
            if reads_copy_data(&query) {
                self.copy_data();
            }
        } else if holds_meta_command
            || self.within != Within::Statement
            || words.iter().any(|word| word == "copy")
            || pgls_statement_splitter::split(&format!("{query};"))
                .ranges
                .len()
                > 1
        {
            self.derail();
        } else {
            self.script
                .actions
                .push(Action::Broken(query.trim().to_string()));
        }
    }

    /// Ends the script before the query, with the meta-commands in it.
    fn derail(&mut self) {
        self.script.actions.truncate(self.actions_before_query);
        self.script.actions.push(Action::Derailed);
        self.derailed = true;
    }

    fn copy_data(&mut self) {
        let mut data = String::new();
        for line in self.lines.by_ref() {
            data.push_str(line);
            if matches!(line, "\\.\n" | "\\.\r\n" | "\\.") {
                // At the end of the file, it may get a line break.
                data.truncate(data.trim_end_matches('\n').len());
                break;
            }
        }
        self.script.actions.push(Action::CopyData(data));
    }

    fn word(&mut self, word: &str) {
        let word = word.to_ascii_lowercase();
        self.words.push(word.clone());
        let words: Vec<_> = self.words.iter().take(4).map(String::as_str).collect();
        let creates_routine = matches!(
            words.as_slice(),
            ["create", "function" | "procedure", ..]
                | ["create", "or", "replace", "function" | "procedure"]
        );
        if creates_routine && self.paren_depth == 0 {
            match word.as_str() {
                "begin" => self.begin_depth += 1,
                "case" if self.begin_depth > 0 => self.begin_depth += 1,
                "end" => self.begin_depth = self.begin_depth.saturating_sub(1),
                _ => {}
            }
        }
    }

    /// The rest of the line at `\`.
    fn meta_command(&mut self, command: &str) {
        let command = command.trim_end();
        let name = command.split_whitespace().next().unwrap_or_default();
        if name.starts_with("\\g") && !self.query.trim().is_empty() {
            self.send();
        }
        self.script
            .actions
            .push(Action::MetaCommand(command.to_string()));
        self.query.push('\n');
        self.holds_meta_command |= !self.query.trim().is_empty();
        if name == "\\copy" {
            if reads_copy_data(&command[1..]) {
                self.copy_data();
            } else if pgls_query::parse(&command[1..]).is_err() {
                self.derail();
            }
        }
    }

    fn line(&mut self, line: &str) {
        let mut at = 0;
        while !self.derailed
            && let Some(c) = line[at..].chars().next()
        {
            let rest = &line[at..];
            // How much of the line is read, and whether it belongs to the query.
            let mut len = c.len_utf8();
            if self.query.trim().is_empty() {
                self.actions_before_query = self.script.actions.len();
            }
            let mut is_query = true;
            match &mut self.within {
                Within::Quote {
                    quote,
                    backslash_escapes,
                } => {
                    if c == '\\' && *backslash_escapes {
                        len += rest[1..].chars().next().map_or(0, char::len_utf8);
                    } else if c == *quote {
                        // A doubled quote ends it and starts the next one, but for the escapes.
                        if rest[1..].starts_with(c) {
                            len = 2;
                        } else {
                            self.within = Within::Statement;
                        }
                    }
                }
                Within::DollarQuote(tag) => {
                    if rest.starts_with(tag.as_str()) {
                        len = tag.len();
                        self.within = Within::Statement;
                    }
                }
                Within::BlockComment(depth, text) => {
                    is_query = false;
                    if rest.starts_with("/*") {
                        len = 2;
                        *depth += 1;
                    } else if rest.starts_with("*/") {
                        len = 2;
                        *depth -= 1;
                    }
                    text.push_str(&rest[..len]);
                    if *depth == 0 {
                        let text = std::mem::take(text);
                        self.script.comments.push(text);
                        self.within = Within::Statement;
                        self.query.push(' ');
                    }
                }
                Within::Statement if rest.starts_with("--") => {
                    is_query = false;
                    len = rest.find(['\n', '\r']).unwrap_or(rest.len());
                    self.script
                        .comments
                        .push(rest[..len].trim_end().to_string());
                    self.query.push(' ');
                }
                Within::Statement if rest.starts_with("/*") => {
                    is_query = false;
                    len = 2;
                    self.within = Within::BlockComment(1, "/*".to_string());
                }
                Within::Statement if c == '\\' => return self.meta_command(rest),
                Within::Statement if c == '\'' || c == '"' => {
                    self.within = Within::Quote {
                        quote: c,
                        backslash_escapes: false,
                    };
                }
                Within::Statement if is_word_start(c) => {
                    len = rest
                        .find(|c| !(is_word_start(c) || c.is_ascii_digit() || c == '$'))
                        .unwrap_or(rest.len());
                    let word = rest[..len].to_string();
                    if word.eq_ignore_ascii_case("e") && rest[len..].starts_with('\'') {
                        len += 1;
                        self.within = Within::Quote {
                            quote: '\'',
                            backslash_escapes: true,
                        };
                    } else {
                        self.word(&word);
                    }
                }
                Within::Statement if c == '$' => {
                    if let Some(end) = rest[1..].find('$') {
                        let tag = &rest[1..=end];
                        if tag.is_empty()
                            || (tag.starts_with(is_word_start)
                                && tag.chars().all(|c| is_word_start(c) || c.is_ascii_digit()))
                        {
                            len = end + 2;
                            self.within = Within::DollarQuote(rest[..len].to_string());
                        }
                    }
                }
                Within::Statement => match c {
                    '(' => self.paren_depth += 1,
                    ')' => self.paren_depth = self.paren_depth.saturating_sub(1),
                    ';' if self.paren_depth == 0 && self.begin_depth == 0 => {
                        self.send();
                        is_query = false;
                    }
                    _ => {}
                },
            }
            if is_query {
                self.query.push_str(&rest[..len]);
            }
            at += len;
        }
    }
}

/// The model reads the data and the statements around it as psql does.
#[test]
fn the_model_reads_a_script() {
    let data = "a\n\n'\nselect 1;\n \\.\n\\.";
    let file = format!(
        "select ';' -- a;\n, $$;$$ /* b; /* c */ */; copy t from stdin; select ('it''s';$a$$$a$)\n{data}\n;\n\
         copy \"from\" to stdout;\n\\copy t from stdin csv\nx\n"
    );
    let script = Script::of(&file);
    let statement = |sql| Action::Statement(Box::new(NormalizedStatements::of(sql).unwrap()));
    assert_eq!(
        script.actions,
        [
            statement("select ';', $$;$$"),
            statement("copy t from stdin"),
            Action::CopyData(data.to_string()),
            Action::Broken("select ('it''s';$a$$$a$)".to_string()),
            statement("copy \"from\" to stdout"),
            Action::MetaCommand("\\copy t from stdin csv".to_string()),
            Action::CopyData("x\n".to_string()),
        ]
    );
    assert_eq!(script.comments, ["-- a;", "/* b; /* c */ */"]);
}

#[test]
fn formatting_changes_nothing_that_psql_does() {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(FILES_DEFAULT);
    let mut runner = TestRunner::new(ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    let strategy = (
        prop::collection::vec(any::<u64>(), 1..=FILE_PARTS_MAX),
        any::<(prop::sample::Index, prop::sample::Index)>(),
    );
    let format = TemplateFormat::new(Template::None);
    // How many files hold COPY data, and how many psql reads to the end.
    let (with_data, whole) = (Cell::new(0), Cell::new(0));
    let result = runner.run(&strategy, |(parts, (from, to))| {
        let file = psql_file(&parts);
        let text = &file.text;
        let expected = Script::of(text);
        with_data.set(with_data.get() + u32::from(!file.copy_data.is_empty()));
        whole.set(whole.get() + u32::from(expected.actions.last() != Some(&Action::Derailed)));

        let offset = |index: prop::sample::Index| {
            TextSize::try_from(text.floor_char_boundary(index.index(text.len() + 1))).unwrap()
        };
        let (from, to) = (offset(from), offset(to));
        let range = TextRange::new(from.min(to), from.max(to));
        for range in [None, Some(range)] {
            let formatted = format.format(text, range);
            let case = || format!("{range:?}\n{text:?}\n{formatted:?}");
            prop_assert!(Script::of(&formatted) == expected, "psql: {}", case());
            let mut rest = &formatted[..];
            for data in &file.copy_data {
                let Some(at) = rest.find(data.as_str()) else {
                    return Err(TestCaseError::fail(format!("{data:?}: {}", case())));
                };
                rest = &rest[at + data.len()..];
            }
            for comment in &file.comments {
                prop_assert!(formatted.contains(comment), "{comment:?}: {}", case());
            }
            if range.is_none() {
                prop_assert!(
                    format.format(&formatted, None) == formatted,
                    "twice: {}",
                    case()
                );
            }
        }
        Ok(())
    });
    println!(
        "{cases} files, {} with COPY data, {} read to the end",
        with_data.get(),
        whole.get()
    );
    if let Err(error) = result {
        panic!("{error}");
    }
}
