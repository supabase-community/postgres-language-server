//! Parses the statement with a keyword at the cursor, for the filter of keyword completions.
//!
//! There are hundreds of keywords, and parsing the statement for each of them takes a second for
//! a PL/pgSQL function of 200 lines. Two things keep this cheap:
//!
//! - If the statement has a syntax error, as it mostly has while it is typed, one parse of the
//!   text before the cursor tells in which states the parser reaches the cursor, and with them
//!   the few keywords it can read there. The others aren't parsed, see [`Accepted`].
//! - A parse stops within a few tokens of its first syntax error, instead of recovering from it to
//!   the end of the statement: a keyword that leads to an error isn't offered.
//!
//! Cost: a request parses the text before the cursor once, and then the statement at most once
//! per keyword that the grammar can read at the cursor, each reusing the tree before the cursor.
//! Of the 350 keywords, no state of the grammar reads more than 111, and most read fewer than 30.
//! Only where the keyword could belong to the token before it, as after `\`, it is one parse per
//! keyword. The tests guard the bound. A completion in the signature of a function of 10,000 lines
//! takes 0.23 s, most of it outside of this module.

use std::{
    collections::HashSet,
    mem,
    ops::{ControlFlow, Range},
    sync::{Arc, Mutex},
};

use pgls_treesitter::context::TreesitterContext;
#[cfg(debug_assertions)]
use pgls_treesitter::goto_node_at_position;
use tree_sitter::{InputEdit, Language, LogType, ParseOptions, ParseState, Parser, Point, Tree};

use crate::providers::helper::word_at_cursor;

/// How much text has to be after the cursor for a parse to stop at an error in it. tree-sitter
/// only tells of the error in its log, which costs more than parsing the rest of a shorter text.
const LOGGED_BYTES_MIN: usize = 100;

/// The most keywords that a state of the grammar reads, except for the one of the error recovery,
/// which reads all. A test checks it.
const STATE_KEYWORDS_MAX: usize = 111;

/// The longest text whose keywords are checked in a build with debug assertions. A check takes a
/// parse per keyword, which is hundreds of times slower than the completion for a long text.
#[cfg(debug_assertions)]
const CHECKED_BYTES_MAX: usize = 2_000;

/// How much of the text the parser gets at a time, about three tokens. It reads on for at
/// most this much after an error.
const READ_BYTES_MAX: usize = 16;

pub(crate) struct KeywordParser<'a> {
    text: &'a str,
    /// The word at the cursor, which the keywords replace.
    word: Range<usize>,
    /// The tree of `text`, edited for each keyword and back.
    tree: Tree,
    /// `None` if the grammar can't be loaded; then no keyword is offered.
    parser: Option<Parser>,
    /// Whether the keywords to try are already those of the state at the cursor.
    tries_state: bool,
    /// Which keywords to parse. Found out for the first keyword: many completions have none.
    accepted: Option<Accepted>,
    /// The statement with a keyword. Its buffer is reused.
    replaced: String,
    /// How many times this parsed, for the tests of the bound.
    pub(crate) parses: usize,
}

impl<'a> KeywordParser<'a> {
    pub(crate) fn new(ctx: &TreesitterContext<'a>) -> Self {
        let mut parser = Parser::new();
        let parser = parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .is_ok()
            .then_some(parser);
        Self {
            text: ctx.text,
            word: word_at_cursor(ctx),
            tree: ctx.tree.clone(),
            parser,
            // At the root of the tree there is no such state, and every keyword is tried.
            tries_state: !ctx.tree.root_node().has_error()
                && ctx.possible_keywords_at_position.len() <= STATE_KEYWORDS_MAX,
            accepted: None,
            replaced: String::new(),
            parses: 0,
        }
    }

    /// Where the keyword starts in the text that [`Self::parse`] parses.
    pub(crate) fn start(&self) -> usize {
        self.word.start
    }

    /// The tree of the statement with `keyword` in place of the word at the cursor, or `None` if
    /// it has a syntax error or the grammar can't read the keyword there.
    pub(crate) fn parse(&mut self, keyword: &str) -> Option<Tree> {
        let tree = self.parse_accepted(keyword);
        #[cfg(debug_assertions)]
        self.check(keyword, tree.as_ref());
        tree
    }

    /// Compares `tree`, from [`Self::parse`], with that of a parse of the whole statement from
    /// scratch, so that every completion of the tests and the fuzzers checks the shortcuts of
    /// this module, and with them the messages of tree-sitter they rely on.
    #[cfg(debug_assertions)]
    fn check(&self, keyword: &str, tree: Option<&Tree>) {
        if self.text.len() > CHECKED_BYTES_MAX || self.parser.is_none() {
            return;
        }
        let (Some(before), Some(after)) = (
            self.text.get(..self.word.start),
            self.text.get(self.word.end..),
        ) else {
            return;
        };
        // The grammar reads some keywords in the middle of a word, like `null` and `check` in
        // `nullcheck`, which Postgres doesn't.
        if before.chars().next_back().is_some_and(is_word) {
            debug_assert!(tree.is_none(), "{keyword} after a word: {before}");
            return;
        }
        let mut parser = Parser::new();
        if parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .is_err()
        {
            return;
        }
        let expected = parser.parse(format!("{before}{keyword}{after}"), None);
        // The filter rejects a keyword that is read as a name.
        let accepted = |tree: &&Tree| {
            !tree.root_node().has_error()
                && goto_node_at_position(tree, self.word.start)
                    .is_none_or(|node| node.kind().starts_with("keyword_"))
        };
        let nodes = |tree: &Tree| tree.root_node().to_sexp();
        debug_assert_eq!(
            tree.filter(accepted).map(nodes),
            expected.as_ref().filter(accepted).map(nodes),
            "`{keyword}` at {} of: {}",
            self.word.start,
            self.text
        );
    }

    fn parse_accepted(&mut self, keyword: &str) -> Option<Tree> {
        let parser = self.parser.as_mut()?;
        let (before, after) = (
            self.text.get(..self.word.start)?,
            self.text.get(self.word.end..)?,
        );

        let parses = &mut self.parses;
        let accepted = self.accepted.get_or_insert_with(|| {
            if before.chars().next_back().is_some_and(is_word) {
                // The keyword would only make the word before it longer.
                return Accepted::Only(HashSet::new());
            }
            if self.tries_state || !Accepted::is_known_after(before) {
                return Accepted::Unknown;
            }
            *parses += 1;
            Accepted::after(parser, before)
        });
        if !accepted.contains(keyword) {
            return None;
        }

        self.replaced.clear();
        self.replaced.push_str(before);
        self.replaced.push_str(keyword);
        self.replaced.push_str(after);

        let start_position = point_at(self.text, self.word.start);
        let edit = InputEdit {
            start_byte: self.word.start,
            old_end_byte: self.word.end,
            new_end_byte: self.word.start + keyword.len(),
            start_position,
            old_end_position: point_at(self.text, self.word.end),
            new_end_position: Point {
                row: start_position.row,
                column: start_position.column + keyword.len(),
            },
        };
        self.tree.edit(&edit);
        self.parses += 1;
        let tree = if after.len() < LOGGED_BYTES_MIN {
            parser.parse(&self.replaced, Some(&self.tree))
        } else {
            parse_until_error(parser, &self.replaced, Some(&self.tree)).0
        };
        // Undo the edit for the next keyword.
        self.tree.edit(&InputEdit {
            old_end_byte: edit.new_end_byte,
            new_end_byte: edit.old_end_byte,
            old_end_position: edit.new_end_position,
            new_end_position: edit.old_end_position,
            ..edit
        });

        tree.filter(|tree| !tree.root_node().has_error())
    }
}

/// The tree of `text`, or `None` if the parser stopped at a syntax error, and its log.
///
/// `ParseState::has_error` isn't enough to stop: it is unset again as soon as the parser has an
/// idea how to recover from the error, which it does several times per line of a PL/pgSQL body.
fn parse_until_error(
    parser: &mut Parser,
    text: &str,
    old_tree: Option<&Tree>,
) -> (Option<Tree>, ParseLog) {
    let log = Arc::new(Mutex::new(ParseLog::of(text)));
    let writer = Arc::clone(&log);
    parser.set_logger(Some(Box::new(move |kind, message| {
        if kind == LogType::Parse
            && let Ok(mut log) = writer.lock()
        {
            log.add(message);
        }
    })));

    // After an error the text ends for the parser. It then has nothing left to recover with and
    // stops within a few tokens, much sooner than it asks `stop_at_error`.
    let mut read =
        |byte: usize, _: Point| read_at(text, byte, log.lock().is_ok_and(|log| log.failed()));
    // tree-sitter asks this every 100 steps.
    let mut stop_at_error = |_: &ParseState| match log.lock() {
        Ok(log) if log.failed() => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    };
    let tree = parser.parse_with_options(
        &mut read,
        old_tree,
        Some(ParseOptions::new().progress_callback(&mut stop_at_error)),
    );
    if tree.is_none() {
        // Or the next parse would resume this one.
        parser.reset();
    }
    parser.set_logger(None);
    let log = log.lock().map(|mut log| mem::take(&mut *log));
    let log = log.unwrap_or_default();
    (tree.filter(|_| !log.failed()), log)
}

/// The part of `text` from `byte` on that the parser gets, at most [`READ_BYTES_MAX`] long. It is
/// empty at the end of `text`, and with `stop` anywhere between two characters.
///
/// tree-sitter must never get nothing in the middle of a character. If it can't decode the
/// character at a position from the bytes it has, it [asks again] for the same position, and
/// decodes the answer without checking that there is one: an empty one is a null pointer, and the
/// process dies. That can't happen here, whatever positions it asks for:
///
/// - Between two characters, it doesn't ask again: a part ends between characters too, so the
///   one at `byte` is complete in it, and it decodes, since `text` is valid UTF-8.
/// - Within a character, the answer isn't empty, also with `stop`.
///
/// [asks again]: https://github.com/tree-sitter/tree-sitter/blob/v0.27.2/lib/src/lexer.c#L111
fn read_at(text: &str, byte: usize, stop: bool) -> &[u8] {
    // The next character always fits.
    const { assert!(READ_BYTES_MAX >= char::MAX_LEN_UTF8) };
    if stop && text.is_char_boundary(byte) {
        return &[];
    }
    let end = text.floor_char_boundary(byte.saturating_add(READ_BYTES_MAX));
    text.as_bytes().get(byte..end).unwrap_or_default()
}

/// The keywords that the grammar can read after a text.
#[derive(Debug, PartialEq, Eq)]
enum Accepted {
    /// Not known: every keyword is parsed.
    Unknown,
    /// The names of the keywords, lowercase. A keyword that doesn't start with one of them is a
    /// syntax error or read as a name. One that starts with a shorter one can parse: where the
    /// grammar expects no name, tree-sitter reads `called` as `call d`.
    Only(HashSet<String>),
}

impl Accepted {
    /// Whether the token before the cursor certainly ends at the end of `before`, whatever
    /// follows it. The next letter could belong to the tag of a dollar quote or a psql command. No
    /// other token goes on with a keyword after whitespace or punctuation, also not the number
    /// `1.`: in `1.e5` a digit follows the `e`.
    fn is_known_after(before: &str) -> bool {
        let mut chars = before.chars();
        match chars.next_back() {
            None => true,
            // The end of a whole tag, `$$` or `$body$`.
            Some('$') => chars.as_str().trim_end_matches(is_word).ends_with('$'),
            Some('\\') => false,
            Some(c) => c.is_ascii_whitespace() || c.is_ascii_punctuation(),
        }
    }

    /// Parses `before` and collects the keywords that have an action in the states in which the
    /// parser reaches its end.
    ///
    /// The grammar is ambiguous, so the parser can be in several states at once, and the tree has
    /// only one of them, if any. The log has all of them: before each token, the parser logs the
    /// state and the position of each version of its stack. Nothing in the API of tree-sitter tells
    /// them: the state after the last leaf of the tree misses keywords in a fifth of the texts.
    fn after(parser: &mut Parser, before: &str) -> Self {
        let (_, log) = parse_until_error(parser, before, None);
        let accepted = Self::from_log(&log);
        debug_assert!(
            accepted != Self::Unknown,
            "tree-sitter logs its parse differently"
        );
        accepted
    }

    /// `Unknown` if the log has no states, or says neither that the parser reached the end nor
    /// that it failed before.
    fn from_log(log: &ParseLog) -> Self {
        if !log.understood {
            Self::Unknown
        } else if log.reached_end() {
            Self::in_states(&log.states)
        } else if log.failed() {
            Self::Only(HashSet::new())
        } else {
            Self::Unknown
        }
    }

    /// The keywords that have an action in one of `states`.
    fn in_states(states: &[u16]) -> Self {
        let language: Language = pgls_treesitter_grammar::LANGUAGE.into();
        let symbols = states
            .iter()
            .filter_map(|state| language.lookahead_iterator(*state))
            .flatten();
        Self::Only(
            symbols
                .filter_map(|symbol| {
                    keyword_of_symbol(language.node_kind_for_id(symbol)?).map(str::to_owned)
                })
                .collect(),
        )
    }

    fn contains(&self, keyword: &str) -> bool {
        match self {
            Self::Unknown => true,
            Self::Only(keywords) => keywords
                .iter()
                .any(|accepted| keyword.starts_with(accepted.as_str())),
        }
    }
}

/// Whether `c` can be in a name, so that a letter after it belongs to the same token.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The keyword that a symbol of the grammar is for: `from` for `keyword_from`. A keyword with
/// several spellings, like `int` and `integer`, has a token for each: `keyword_int_token1`.
fn keyword_of_symbol(symbol: &str) -> Option<&str> {
    let name = symbol.strip_prefix("keyword_")?;
    let without_number = name.trim_end_matches(|c: char| c.is_ascii_digit());
    Some(without_number.strip_suffix("_token").unwrap_or(name))
}

/// What the log of a parse says about its states and errors, which the tree doesn't.
///
/// The messages aren't an API of tree-sitter. If an upgrade rewords one of them, more keywords are
/// parsed or parses stop later, but no keyword gets lost:
///
/// - `process`: no states are known, so every keyword is parsed.
/// - `lexed_lookahead sym:end` or `accept`: the position also tells that the end is reached.
/// - `resume`: no parse stops early, and the states of the recovery are added to the others.
#[derive(Debug, Default, PartialEq, Eq)]
struct ParseLog {
    /// The states in which the parser is at `position`, the furthest one so far.
    states: Vec<u16>,
    position: (usize, usize),
    /// Where the last token of the text ends at the latest.
    end: (usize, usize),
    /// Whether the parser read the end of the text as a token.
    lexed_end: bool,
    /// Whether the parser finished a tree.
    accepted: bool,
    /// Whether every way to read the text got stuck. The parser reads it in all the ways the
    /// grammar allows at once. When none can go on, it [resumes] the best one by inserting or
    /// skipping tokens.
    ///
    /// [resumes]: https://github.com/tree-sitter/tree-sitter/blob/v0.27.2/lib/src/parser.c#L1882
    resumed: bool,
    /// Whether the log had a state at all.
    understood: bool,
}

impl ParseLog {
    fn of(text: &str) -> Self {
        let end = point_at(text, text.trim_end().len());
        Self {
            end: (end.row, end.column),
            ..Self::default()
        }
    }

    /// Whether the parser got to the end of the text without an error.
    fn reached_end(&self) -> bool {
        self.lexed_end || self.accepted || self.position >= self.end
    }

    /// Whether the parser got stuck before the end, so that the tree has an error for certain.
    fn failed(&self) -> bool {
        self.resumed && !self.reached_end()
    }

    /// Reads a message, see the `LOG` calls in tree-sitter's `parser.c`.
    fn add(&mut self, message: &str) {
        // From there on, the parser recovers from an error.
        if self.resumed {
            return;
        }
        if let Some(process) = message.strip_prefix("process ") {
            let Some((state, position)) = parse_process(process) else {
                return;
            };
            self.understood = true;
            if position > self.position {
                self.position = position;
                self.states.clear();
            }
            if position == self.position && !self.states.contains(&state) {
                self.states.push(state);
            }
        } else if message.starts_with("lexed_lookahead sym:end,") {
            self.lexed_end = true;
        } else if message == "accept" {
            self.accepted = true;
        } else if message.starts_with("resume ") {
            self.resumed = true;
        }
    }
}

/// The state and the row and column of `version:0, version_count:1, state:12, row:0, col:7`.
fn parse_process(message: &str) -> Option<(u16, (usize, usize))> {
    let mut fields = message
        .split(", ")
        .filter_map(|field| field.split_once(':'));
    let mut field = |name: &str| fields.find(|(n, _)| *n == name).map(|(_, value)| value);
    let state = field("state")?.parse().ok()?;
    let row = field("row")?.parse().ok()?;
    let col = field("col")?.parse().ok()?;
    Some((state, (row, col)))
}

/// The row and the byte column of `byte` in `text`. Rows end at `\n` only, as in tree-sitter.
fn point_at(text: &str, byte: usize) -> Point {
    let before = text.as_bytes().get(..byte).unwrap_or_default();
    let line_start = before
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);

    Point {
        row: before.iter().filter(|b| **b == b'\n').count(),
        column: byte - line_start,
    }
}

#[cfg(test)]
mod tests {
    use pgls_treesitter::goto_node_at_position;
    use pgls_treesitter::{TreeSitterContextParams, context::TreesitterContext};
    use tree_sitter::{InputEdit, Parser, Tree};

    use super::{
        Accepted, KeywordParser, LogType, ParseLog, READ_BYTES_MAX, STATE_KEYWORDS_MAX, is_word,
        parse_until_error, point_at, read_at,
    };
    use crate::providers::{ALL_KEYWORDS, keywords_to_try};

    /// The bound on the parses of a request: the text before the cursor, and the keywords the
    /// grammar can read there. The most in one state is 112; an ambiguous text can be in several.
    const PARSES_MAX: usize = 120;

    fn parse(text: &str) -> Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("the SQL grammar");
        parser.parse(text, None).expect("a tree")
    }

    fn with_parser<T>(
        text: &str,
        cursor: usize,
        f: impl FnOnce(&TreesitterContext, &mut KeywordParser) -> T,
    ) -> T {
        let tree = parse(text);
        let ctx = TreesitterContext::to_complete(TreeSitterContextParams {
            position: u32::try_from(cursor).expect("short").into(),
            text,
            tree: &tree,
            server_version_num: None,
        });
        f(&ctx, &mut KeywordParser::new(&ctx))
    }

    /// Compares every keyword at `cursor` with a parse of the whole statement from scratch, and
    /// returns the number of parses.
    fn check(text: &str, cursor: usize) -> usize {
        with_parser(text, cursor, |ctx, parser| {
            let word = parser.word.clone();
            // The grammar reads some keywords in the middle of a word, like `null` and `check` in
            // `nullcheck`, which Postgres doesn't.
            let in_word = text[..word.start].chars().next_back().is_some_and(is_word);
            for keyword in keywords_to_try(ctx) {
                let replaced = format!(
                    "{}{}{}",
                    &text[..word.start],
                    keyword.name,
                    &text[word.end..]
                );
                let is_keyword = |tree: &Tree| {
                    goto_node_at_position(tree, word.start)
                        .is_none_or(|node| node.kind().starts_with("keyword_"))
                };
                let expected = Some(parse(&replaced))
                    .filter(|tree| !in_word && !tree.root_node().has_error() && is_keyword(tree))
                    .map(|tree| tree.root_node().to_sexp());
                let actual = parser
                    .parse(keyword.name)
                    .filter(is_keyword)
                    .map(|tree| tree.root_node().to_sexp());
                assert_eq!(actual, expected, "{} at {cursor} in {text}", keyword.name);
            }
            parser.parses
        })
    }

    /// The keywords and their trees are those of a full parse per keyword, also where the parser
    /// is in several states at the cursor, the statement has an error, or the last token could go
    /// on with the keyword.
    #[test]
    fn matches_a_parse_per_keyword() {
        let statements = [
            "select a.b, 1. from t where x = 'a' and y ",
            "select é from \"Ü\" u join lateral (select 1) v on true",
            "create function f(a int, b text) returns int language sql as $$ select 1 $$",
            "create function f(a int) returns int language plpgsql as $$ begin if a then end if; end $$",
            "create table t (id int primary key, x character varying(3) not null)",
            "grant usage, select on schema s to bob",
            "select -- c\n 1 /* d */ + 2; select 3",
            "select ) from",
            "insert into t values (1) on conflict do nothing",
            "explain (analyze, ver) select 1",
            "select a1.b, é.c, \"x\".d, $1.e, a.b[1] from t1 a1",
            "create function f() returns int as $a$ select 1 $a$; select $$x$$, $b$y$b$",
        ];
        for text in statements {
            let mut boundaries: Vec<usize> = pgls_query::scan(text)
                .map(|scanned| {
                    let ranges = scanned.tokens.iter().filter_map(|token| token.range());
                    ranges
                        .flat_map(|range| [range.start().into(), range.end().into()])
                        .collect()
                })
                .unwrap_or_default();
            boundaries.push(text.len());
            for cursor in boundaries {
                check(text, cursor);
            }
        }
    }

    /// The same at a sample of the regression SQL of Postgres, where the bound holds too.
    #[test]
    fn matches_a_parse_per_keyword_in_regression_sql() {
        const SAMPLE_STRIDE: usize = 331;
        const TEXT_LEN_MAX: usize = 400;

        let version = pgls_postgres_regress::version(18).expect("the fixtures of the version");
        let mut parses_max = 0;
        let mut checked = 0;
        let files = version.files();
        let statements = files
            .iter()
            .flat_map(|file| file.statements.iter().map(|stmt| file.sql(stmt)))
            .filter(|sql| sql.len() <= TEXT_LEN_MAX);
        for (i, sql) in statements.step_by(SAMPLE_STRIDE).enumerate() {
            // A different part of each statement: the start of a word.
            let starts: Vec<usize> = sql
                .match_indices(char::is_whitespace)
                .map(|(at, space)| at + space.len())
                .collect();
            let Some(cursor) = starts.get(i % starts.len().max(1)) else {
                continue;
            };
            parses_max = parses_max.max(check(sql, *cursor));
            // The user is typing the statement: nothing follows.
            parses_max = parses_max.max(check(&format!("{}x", &sql[..*cursor]), *cursor));
            // The end of a word right before punctuation, and after that.
            let ends: Vec<usize> = sql
                .char_indices()
                .zip(sql.chars().skip(1))
                .filter(|((_, c), next)| is_word(*c) && next.is_ascii_punctuation())
                .map(|((at, c), _)| at + c.len_utf8())
                .collect();
            if let Some(end) = ends.get(i % ends.len().max(1)) {
                parses_max = parses_max.max(check(sql, *end));
                parses_max = parses_max.max(check(sql, *end + 1));
            }
            checked += 2;
        }
        assert!(checked > 100, "{checked}");
        assert!(parses_max <= PARSES_MAX, "{parses_max}");
    }

    /// The parser gets nothing only at the end of the text or where it is told to stop, and there
    /// only between two characters. Else it gets whole characters, but for the first.
    #[test]
    fn reads_whole_characters() {
        let text = "aé€😀 ".repeat(8);
        for byte in 0..text.len() + 3 {
            let rest = text.as_bytes().get(byte..).unwrap_or_default();
            let part = read_at(&text, byte, false);
            assert!(rest.starts_with(part), "{byte}");
            assert!(part.len() <= READ_BYTES_MAX, "{byte}");
            assert_eq!(part.is_empty(), rest.is_empty(), "{byte}");
            assert!(
                rest.is_empty() || text.is_char_boundary(byte + part.len()),
                "{byte}"
            );

            let stopped = read_at(&text, byte, true);
            if text.is_char_boundary(byte) || byte > text.len() {
                assert!(stopped.is_empty(), "{byte}");
            } else {
                assert_eq!(stopped, part, "{byte}");
            }
        }
    }

    /// Parses `text` in parts and stopping at an error, and compares that with a parse that gets
    /// all of it.
    fn check_parse_until_error(text: &str, old_tree: Option<&Tree>) {
        let mut parser = Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("the SQL grammar");
        let (tree, log) = parse_until_error(&mut parser, text, old_tree);

        let mut expected = ParseLog::of(text);
        let (expected_tree, messages) = logged_parse(text, old_tree);
        for message in messages {
            expected.add(&message);
        }
        assert_eq!(log, expected, "{text:?}");
        assert_eq!(tree.is_none(), log.failed(), "{text:?}");
        if let Some(tree) = tree {
            assert_eq!(
                tree.root_node().to_sexp(),
                expected_tree.root_node().to_sexp(),
                "{text:?}"
            );
        } else {
            assert!(expected_tree.root_node().has_error(), "{text:?}");
        }
        // Nothing of the parse is left for the next one.
        let next = parser.parse("select 1", None).expect("a tree");
        assert!(!next.root_node().has_error(), "{text:?}");
    }

    /// A character at every offset from the end of a part, after an error: tree-sitter died where
    /// it crossed that end.
    #[test]
    fn stops_at_an_error_before_multibyte_characters() {
        for error in ["select ) ", "select a from t_c'(id ", "a b "] {
            for padding in 0..2 * READ_BYTES_MAX {
                for c in ['é', '€', '😀'] {
                    let text = format!("{error}{} {c}{c}{c} c", "x".repeat(padding));
                    check_parse_until_error(&text, None);
                }
            }
        }
    }

    /// Random text with characters of 1 to 4 bytes, up to every position and with a keyword at
    /// it, from scratch and with the tree of the text. `PGLS_KEYWORD_PARSER_CASES` sets how many
    /// parses to check, and `PGLS_KEYWORD_PARSER_SEED` the random text.
    #[test]
    fn stops_at_errors_in_random_text() {
        const PIECES: &[&str] = &[
            "é",
            "€",
            "😀",
            "ü",
            "日本",
            "🦀🦀",
            "x",
            "a1",
            " ",
            " ",
            " ",
            "\n",
            "\t",
            ")",
            "(",
            "'",
            "\"",
            "$$",
            "$é$",
            ";",
            ",",
            ".",
            "::",
            "--",
            "/*",
            "*/",
            "\\",
            "=",
            "1",
            "1.",
            "select ",
            "from ",
            "where ",
            "insert into ",
            "values ",
            "create table ",
            "int ",
            "create function f() returns int as ",
            "begin ",
            "end",
            "primary key",
            "as ",
            "and ",
        ];
        let setting = |name: &str, default: u64| {
            std::env::var(name).map_or(default, |value| value.parse().expect("a number"))
        };
        let cases = setting("PGLS_KEYWORD_PARSER_CASES", 4_000);
        let mut state = setting("PGLS_KEYWORD_PARSER_SEED", 1);
        // splitmix64
        let mut random = |below: usize| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            usize::try_from((z ^ (z >> 31)) % below as u64).expect("small")
        };

        let mut checked = 0;
        while checked < cases {
            let text: String = (0..1 + random(24))
                .map(|_| PIECES[random(PIECES.len())])
                .collect();
            let tree = parse(&text);
            for (at, _) in text.char_indices().chain([(text.len(), ' ')]) {
                let (before, after) = text.split_at(at);
                check_parse_until_error(before, None);

                let word = after.len() - after.trim_start_matches(is_word).len();
                let keyword = ALL_KEYWORDS[random(ALL_KEYWORDS.len())].name;
                let replaced = format!("{before}{keyword}{}", &after[word..]);
                let mut edited = tree.clone();
                edited.edit(&InputEdit {
                    start_byte: at,
                    old_end_byte: at + word,
                    new_end_byte: at + keyword.len(),
                    start_position: point_at(&text, at),
                    old_end_position: point_at(&text, at + word),
                    new_end_position: point_at(&replaced, at + keyword.len()),
                });
                check_parse_until_error(&replaced, Some(&edited));
                check_parse_until_error(&replaced, None);
                checked += 3;
            }
        }
    }

    /// The messages that tree-sitter logs for `text`.
    fn messages(text: &str) -> Vec<String> {
        logged_parse(text, None).1
    }

    /// The tree of `text`, parsed in one part to its end, and the messages of the parse.
    fn logged_parse(text: &str, old_tree: Option<&Tree>) -> (Tree, Vec<String>) {
        let (sender, messages) = std::sync::mpsc::channel();
        let mut parser = Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("the SQL grammar");
        parser.set_logger(Some(Box::new(move |kind, message| {
            if kind == LogType::Parse {
                sender.send(message.to_owned()).expect("the receiver");
            }
        })));
        let tree = parser.parse(text, old_tree).expect("a tree");
        drop(parser);
        (tree, messages.iter().collect())
    }

    /// The cursor touches punctuation after a word or a dollar quote, or is at the end of a
    /// statement without an error.
    #[test]
    fn parses_few_keywords_next_to_punctuation() {
        for text in [
            "create table t (a int not null,| b int)",
            "create table t (a bigint|[] default null, b int)",
            "select * from t p where p.id = n a|.parent_id",
            "select * from o join c ord on ord a|.customer_id = c.id",
            "select a1.| from t a1",
            "select 1.| from t",
            "select inet '192.|168.0.1'",
            "select é|.a from t é",
            "create function f() returns int language sql as $$ select 1 $$;|",
            "create function f() returns int language sql as $body$ selec 1 $body$;|",
            "select a, b from t |",
            "create view v as select a from t\n|",
        ] {
            let cursor = text.find('|').expect("a cursor");
            let parses = check(&text.replace('|', ""), cursor);
            assert!(parses <= PARSES_MAX, "{parses} at {text}");
        }
    }

    /// If a new version of tree-sitter rewords a message, no keyword gets lost, and this test
    /// fails to tell that completions got slower.
    #[test]
    fn a_reworded_log_loses_no_keyword() {
        // The parser gets stuck at the end, before it, or not at all.
        let texts = [
            "",
            "select * from t ",
            "select a, ",
            "create table t (id int ",
            "select 1; ",
            "select 1 -- c\n ",
            "select ) from ",
        ];
        let known = ["process ", "lexed_lookahead sym:end,", "accept", "resume "];
        let all: Vec<Vec<String>> = texts.iter().map(|text| messages(text)).collect();
        for known in known {
            assert!(
                all.iter().flatten().any(|m| m.starts_with(known)),
                "tree-sitter doesn't log `{known}` anymore"
            );
        }

        for (text, messages) in texts.iter().zip(&all) {
            let read = |reworded: &str| {
                let mut log = ParseLog::of(text);
                for message in messages {
                    if !reworded.is_empty() && message.starts_with(reworded) {
                        log.add(&format!("reworded {message}"));
                    } else {
                        log.add(message);
                    }
                }
                log
            };
            let original = read("");
            let expected = Accepted::from_log(&original);
            assert_ne!(expected, Accepted::Unknown, "{text}");
            for reworded in known {
                let log = read(reworded);
                assert!(!log.failed() || original.failed(), "{reworded}: {text}");
                let accepted = Accepted::from_log(&log);
                for keyword in ALL_KEYWORDS {
                    assert!(
                        accepted.contains(keyword.name) || !expected.contains(keyword.name),
                        "{} without `{reworded}`: {text}",
                        keyword.name
                    );
                }
            }
            assert_eq!(Accepted::from_log(&read("process ")), Accepted::Unknown);
        }

        // Neither the end nor an error.
        let mut log = ParseLog::of("select 1");
        log.add("process version:0, version_count:1, state:1, row:0, col:0");
        assert_eq!(Accepted::from_log(&log), Accepted::Unknown);
    }

    /// The grammar reads few keywords in any of its states, which bounds the parses.
    #[test]
    fn states_read_few_keywords() {
        let language: tree_sitter::Language = pgls_treesitter_grammar::LANGUAGE.into();
        // State 0 is the one for recovering from errors, which reads every token. A parse stops
        // before it gets there.
        for state in 1..language.parse_state_count() {
            let state = u16::try_from(state).expect("a state");
            let accepted = Accepted::in_states(&[state]);
            let keywords = ALL_KEYWORDS
                .iter()
                .filter(|keyword| accepted.contains(keyword.name))
                .count();
            assert!(
                keywords <= STATE_KEYWORDS_MAX,
                "{keywords} in state {state}"
            );
        }
    }

    /// The number of parses doesn't grow with the statement, and is far from one per keyword.
    #[test]
    fn parses_only_keywords_that_fit() {
        let function = |lines: usize| {
            format!(
                "create function f(a int, b text) returns int language plpgsql as $$ begin\n{}end $$",
                "if a > 1 then a := 2; end if;\n".repeat(lines)
            )
        };
        let parses = |text: &str, before: &str| {
            let cursor = text.find(before).expect("the cursor");
            with_parser(text, cursor, |ctx, parser| {
                for keyword in keywords_to_try(ctx) {
                    parser.parse(keyword.name);
                }
                parser.parses
            })
        };
        for before in [
            "function", "f(", "a int", "text", "returns", "language", "as $$",
        ] {
            let short = parses(&function(1), before);
            assert_eq!(parses(&function(200), before), short, "{before}");
            assert!(short <= PARSES_MAX, "{before}: {short}");
        }
    }
}
