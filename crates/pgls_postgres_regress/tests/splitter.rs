//! Checks the statement boundaries of the splitter on every file of Postgres' regression suite of
//! every supported version: against the statements the fixtures were recorded with, and against
//! libpg_query's parser. The differences are snapshotted per version, so a new one fails the test
//! and a fixed one shows up as a diff.
//!
//! The fixtures key each verdict by the range of the statement Postgres was sent, so a fix of the
//! splitter shows up in the first check until the fixtures are re-recorded with
//! `just record-regress <major>`; the verdicts stay valid in the meantime.
//!
//! The parser can't take a whole file, since the files hold statements Postgres rejects. So the
//! second check starts at each statement of the splitter and looks for the statement psql sends
//! from there: psql ends a statement at a `;` outside of parentheses and `BEGIN ... END`, so it's
//! the shortest text up to a `;` that the parser reads as one statement. If that isn't one
//! statement of the splitter, the splitter cut it in pieces, ran past its end, or both.
//!
//! Where no text up to a `;` parses, e.g. at a statement with a syntax error, the check moves on
//! to the next statement of the splitter. Such a statement is tried with the statements after it
//! too, since the splitter may have cut at a `;` inside it, e.g. in a `BEGIN ATOMIC` body.
//!
//! The last check puts each statement keyword the splitter cuts at after the prefixes of the
//! statements, where a `;` is missing, and compares the cuts with what Postgres' grammar forces
//! (`SplitResult::missed_cut` and `SplitResult::parser_difference`). Its parser runs the parse
//! tables of the grammar, and reads every statement of the fixtures that libpg_query reads.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use pgls_postgres_regress::{File, Version};
use pgls_query::LrParser;
use pgls_query::protobuf::Token;
use pgls_text_size::{TextRange, TextSize};

/// How many statements of the splitter after a statement are scanned for the end of the
/// statement. A wrong cut makes a handful of fragments; the limit bounds the scan of a long run of
/// statements without a `;`, and of the statements after one that doesn't parse.
const SCANNED_STATEMENTS_MAX: usize = 16;

/// How many `;` the check tries as the end of a statement. A `BEGIN ATOMIC` body holds one per
/// statement.
const TRIED_SEMICOLONS_MAX: usize = 64;

/// How many characters of a statement the report shows.
const REPORTED_CHARS_MAX: usize = 80;

/// How many texts per finding the reports of the grammar checks show, the shortest first.
const REPORTED_TEXTS_MAX: usize = 20;

/// How many states at the top of the parser's stack tell the prefixes of the cut check apart. One
/// state is the position in a rule; two also tell what the rule is part of, and keep the check
/// at seconds.
const PREFIX_KEY_STATES: usize = 2;

/// The most prefixes [`Prefixes::synthesised`] finds. The parser has about 3,800 states, so
/// fewer pairs of them are reached; the limit stops a misread of the tables.
const SYNTHESISED_PREFIXES_MAX: usize = 2_000_000;

/// A statement for each keyword the splitter starts a statement at without a `;`, put after the
/// prefixes by the cut check.
const STATEMENTS_AFTER_PREFIX: [&str; 7] = [
    "with x as (select 1) select * from x",
    "select a from t",
    "insert into t values (1)",
    "update t set a = 1",
    "delete from t where a = 1",
    "create table t (a int)",
    "alter table t add column b int",
];

#[test]
fn splitter_agrees_with_recordings() {
    for version in pgls_postgres_regress::versions() {
        let mut statements = 0;
        let mut entries = Vec::new();
        for file in version.files() {
            statements += file.statements.len();
            for difference in Difference::all(&file) {
                entries.push(difference.entry(&file));
            }
        }
        let mut report = format!(
            "{}: {statements} recorded statements, {} differences\n",
            version.tag,
            entries.len()
        );
        for entry in entries {
            report.push('\n');
            report.push_str(&entry);
        }
        insta::assert_snapshot!(format!("splitter_vs_recorded_{}", version.major), report);
    }
}

#[test]
fn grammar_reads_what_the_parser_reads() {
    let statements = parsed_statements();
    let unread = statements
        .iter()
        .filter(|sql| !LrParser::parses(sql))
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert!(
        unread.is_empty(),
        "{} of {} statements that libpg_query parses don't parse with `LrParser`:\n{}",
        unread.len(),
        statements.len(),
        shortest(&unread)
    );
}

#[test]
fn splitter_cuts_where_the_grammar_does() {
    Prefixes::of(&parsed_statements()).assert_splitter_cuts_where_the_grammar_does();
}

/// The cut check on prefixes synthesised from the parse tables rather than taken from the
/// regression statements, which reach fewer of the parser's states: a shortest token sequence per
/// state of the parser after it. The nightly workflow runs it, as it takes minutes.
#[test]
#[ignore = "takes minutes; run by the nightly workflow"]
fn splitter_cuts_where_the_grammar_does_after_synthesised_prefixes() {
    Prefixes::synthesised().assert_splitter_cuts_where_the_grammar_does();
}

/// The texts that the cut checks put a statement before, the shortest per state of the parser
/// after it, by the top [`PREFIX_KEY_STATES`] states.
struct Prefixes(BTreeMap<Vec<u16>, String>);

impl Prefixes {
    /// The prefixes of `statements`.
    fn of(statements: &BTreeSet<String>) -> Self {
        let mut prefixes = Self(BTreeMap::new());
        for sql in statements {
            let Some(tokens) = LrParser::tokens(sql) else {
                continue;
            };
            let mut parser = LrParser::new();
            for (token, range) in tokens {
                if !parser.push(token) {
                    break;
                }
                // A token rewritten by the one after it is a different token at the end of a
                // prefix.
                if matches!(
                    token,
                    Token::Ascii59
                        | Token::FormatLa
                        | Token::NotLa
                        | Token::NullsLa
                        | Token::WithLa
                        | Token::WithoutLa
                ) {
                    continue;
                }
                prefixes.insert(&parser, &sql[..usize::from(range.end())]);
            }
        }
        prefixes
    }

    /// A shortest token sequence for each state of the parser it reaches, found breadth first
    /// from the start of a text, each token written as one text the scanner reads as it. A
    /// sequence is kept only if its text parses to the same states, which leaves out the tokens
    /// that `base_yylex` rewrites, like `NOT` before `IN`. Cost: O(prefixes × tokens) steps of
    /// the parser, at most [`SYNTHESISED_PREFIXES_MAX`] prefixes.
    fn synthesised() -> Self {
        let words = Self::words();
        let mut prefixes = Self(BTreeMap::new());
        let mut queue = VecDeque::from([(LrParser::new(), String::new())]);
        while let Some((parser, text)) = queue.pop_front() {
            for (token, word) in &words {
                let mut next = parser.clone();
                if !next.push(*token) || prefixes.0.contains_key(Self::key(&next)) {
                    continue;
                }
                let text = if text.is_empty() {
                    word.clone()
                } else {
                    format!("{text} {word}")
                };
                let mut reread = LrParser::new();
                let reads_alike = LrParser::tokens(&text)
                    .is_some_and(|tokens| tokens.iter().all(|&(token, _)| reread.push(token)))
                    && reread == next;
                if !reads_alike {
                    continue;
                }
                assert!(
                    prefixes.0.len() < SYNTHESISED_PREFIXES_MAX,
                    "more than {SYNTHESISED_PREFIXES_MAX} synthesised prefixes"
                );
                prefixes.insert(&next, &text);
                queue.push_back((next, text));
            }
        }
        prefixes
    }

    /// A text for each token of the grammar that the scanner reads as that token alone: a sample
    /// of the tokens that aren't keywords, and the keywords, by their names. `;` is left out, as it ends
    /// the statement.
    fn words() -> Vec<(Token, String)> {
        let keywords = (0..=i32::from(u16::MAX))
            .filter_map(|value| Token::try_from(value).ok())
            .filter_map(|token| {
                let name = token.as_str_name().to_ascii_lowercase();
                Some(name.strip_suffix("_p").unwrap_or(&name).to_owned()).filter(|name| {
                    name.bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                })
            });
        let others = [
            "x", "1", "1.5", "'a'", "b'1'", "x'1f'", "$1", "~~", "::", "..", ":=", "=>", "<=",
            ">=", "<>", "(", ")", "[", "]", ",", ":", ".", "+", "-", "*", "/", "%", "^", "<", ">",
            "=",
        ]
        .map(str::to_owned);
        let mut words = BTreeMap::new();
        for word in others.into_iter().chain(keywords) {
            if let Some([(token, _)]) = LrParser::tokens(&word).as_deref() {
                words.entry(*token).or_insert(word);
            }
        }
        words.into_iter().collect()
    }

    /// The top [`PREFIX_KEY_STATES`] states of `parser`, which tell its prefixes apart.
    fn key(parser: &LrParser) -> &[u16] {
        let states = parser.states();
        &states[states.len().saturating_sub(PREFIX_KEY_STATES)..]
    }

    /// Keeps `prefix` for the states of `parser` after it, if it's the shortest so far.
    fn insert(&mut self, parser: &LrParser, prefix: &str) {
        let shortest = self
            .0
            .entry(Self::key(parser).to_vec())
            .or_insert_with(|| prefix.to_owned());
        if prefix.len() < shortest.len() {
            prefix.clone_into(shortest);
        }
    }

    /// Puts each of [`STATEMENTS_AFTER_PREFIX`] after each prefix, where a `;` is missing, and
    /// checks that the splitter cuts where the grammar forces a cut, and doesn't cut text that
    /// parses as a whole.
    fn assert_splitter_cuts_where_the_grammar_does(&self) {
        let mut missed = Vec::new();
        let mut cut_whole = Vec::new();
        for prefix in self.0.values() {
            for after in STATEMENTS_AFTER_PREFIX {
                let sql = format!("{prefix}\n{after}");
                let split = pgls_statement_splitter::split(&sql);
                if matches!(split.missed_cut(&sql), Ok(Some(_))) {
                    missed.push(sql);
                } else if matches!(
                    split.parser_difference(&sql, pgls_pretty_print::normalize_ast),
                    Ok(Some(_))
                ) && !split.has_bare_label_cut(&sql)
                {
                    cut_whole.push(sql);
                }
            }
        }
        assert!(
            missed.is_empty() && cut_whole.is_empty(),
            "{} prefixes and {} statements after them:\n\
             {} texts where the grammar forces a cut that the splitter misses:\n{}\n\
             {} texts that parse as a whole that the splitter cuts:\n{}",
            self.0.len(),
            STATEMENTS_AFTER_PREFIX.len(),
            missed.len(),
            shortest(&missed),
            cut_whole.len(),
            shortest(&cut_whole),
        );
    }
}

/// The distinct statements of the fixtures of every version that libpg_query parses.
fn parsed_statements() -> BTreeSet<String> {
    let mut statements = BTreeSet::new();
    for version in pgls_postgres_regress::versions() {
        for file in version.files() {
            for statement in &file.statements {
                let sql = file.sql(statement);
                if !statements.contains(sql) && pgls_query::parse(sql).is_ok() {
                    statements.insert(sql.to_owned());
                }
            }
        }
    }
    statements
}

/// The shortest [`REPORTED_TEXTS_MAX`] of `texts`, one per line.
fn shortest(texts: &[impl AsRef<str>]) -> String {
    let mut texts = texts.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
    texts.sort_by_key(|sql| (sql.len(), *sql));
    texts
        .into_iter()
        .take(REPORTED_TEXTS_MAX)
        .map(|sql| format!("  {sql:?}\n"))
        .collect()
}

/// Overlapping statements of the recording and the splitter that differ. Either side is empty
/// where the other has a statement that overlaps none of its own.
struct Difference {
    recorded: Vec<TextRange>,
    splitter: Vec<TextRange>,
}

impl Difference {
    fn all(file: &File) -> Vec<Difference> {
        let recorded = file
            .statements
            .iter()
            .map(|statement| statement.range)
            .collect::<Vec<_>>();
        let splitter = pgls_postgres_regress::split(&file.source);
        let (mut r, mut s) = (0, 0);
        let mut differences = Vec::new();
        loop {
            let (next_recorded, next_splitter) = (recorded.get(r), splitter.get(s));
            if next_recorded.is_some() && next_recorded == next_splitter {
                r += 1;
                s += 1;
                continue;
            }
            // The statement that starts first opens the difference, and every statement that
            // overlaps it joins. Statements aren't empty, so every round takes at least the first
            // one, and the loop ends after both lists.
            let Some(mut end) = [next_recorded, next_splitter]
                .into_iter()
                .flatten()
                .min_by_key(|range| range.start())
                .map(|range| range.end())
            else {
                break;
            };
            let mut difference = Difference {
                recorded: Vec::new(),
                splitter: Vec::new(),
            };
            loop {
                let mut grew = false;
                for (ranges, index, taken) in [
                    (&recorded, &mut r, &mut difference.recorded),
                    (&splitter, &mut s, &mut difference.splitter),
                ] {
                    while let Some(&range) = ranges.get(*index).filter(|x| x.start() < end) {
                        end = end.max(range.end());
                        taken.push(range);
                        *index += 1;
                        grew = true;
                    }
                }
                if !grew {
                    break;
                }
            }
            differences.push(difference);
        }
        differences
    }

    fn entry(&self, file: &File) -> String {
        let start = self
            .recorded
            .iter()
            .chain(&self.splitter)
            .map(|range| range.start())
            .min()
            .unwrap_or_default();
        let mut entry = format!("{}.sql:{}:\n", file.name, location(file, start));
        for (side, ranges) in [("recorded", &self.recorded), ("splitter", &self.splitter)] {
            for &range in ranges {
                entry.push_str(&format!(
                    "  {side} {}-{} {}\n",
                    location(file, range.start()),
                    location(file, range.end()),
                    excerpt(&file.source[range])
                ));
            }
        }
        entry
    }
}

#[test]
fn splitter_agrees_with_parser() {
    for version in pgls_postgres_regress::versions() {
        insta::assert_snapshot!(
            format!("splitter_vs_parser_{}", version.major),
            report(&version)
        );
    }
}

/// The statement psql sends from the start of a statement of the splitter, where that differs
/// from the splitter's.
struct Mismatch {
    /// The parser's statement, with its `;`.
    parser: TextRange,
    /// The statements of the splitter that overlap it.
    splitter: Vec<TextRange>,
}

#[derive(Default)]
struct Counts {
    statements: usize,
    /// Statements where no text up to a `;` parses.
    unchecked: usize,
    /// Statements where a limit stopped the search for the end.
    limits_hit: usize,
}

fn report(version: &Version) -> String {
    let mut entries = Vec::new();
    let mut counts = Counts::default();
    for file in version.files() {
        for mismatch in mismatches(&file, &mut counts) {
            entries.push(entry(&file, &mismatch));
        }
    }
    let mut report = format!(
        "{}: {} statements, {} not checked because no text up to a `;` parses, {} mismatches\n",
        version.tag,
        counts.statements,
        counts.unchecked,
        entries.len()
    );
    if counts.limits_hit > 0 {
        report.push_str(&format!(
            "{} statements hit a limit: more than {SCANNED_STATEMENTS_MAX} statements without a \
             `;` or {TRIED_SEMICOLONS_MAX} `;` tried\n",
            counts.limits_hit
        ));
    }
    for entry in entries {
        report.push('\n');
        report.push_str(&entry);
    }
    report
}

fn mismatches(file: &File, counts: &mut Counts) -> Vec<Mismatch> {
    let ranges = pgls_postgres_regress::split(&file.source);
    counts.statements += ranges.len();
    let mut mismatches = Vec::new();
    let mut index = 0;
    while let Some(&range) = ranges.get(index) {
        let Some(parser) = parser_statement(file, &ranges[index..], counts) else {
            counts.unchecked += 1;
            index += 1;
            continue;
        };
        let overlapping = ranges[index..]
            .iter()
            .take_while(|range| range.start() < parser.end())
            .copied()
            .collect::<Vec<_>>();
        index += overlapping.len().max(1);
        if overlapping != [TextRange::new(range.start(), parser.end())] {
            mismatches.push(Mismatch {
                parser,
                splitter: overlapping,
            });
        }
    }
    mismatches
}

/// The statement psql sends from the start of `ranges[0]`: the shortest text up to a `;` that the
/// parser reads as one statement. At the end of the file, the text up to the end counts too.
///
/// The `;` are first looked for up to the first statement of the splitter that ends with one. If
/// none of them ends a statement, the splitter may have cut at a `;` inside the statement, e.g. in
/// a `BEGIN ATOMIC` body, so the `;` of the statements after it are tried too.
fn parser_statement(file: &File, ranges: &[TextRange], counts: &mut Counts) -> Option<TextRange> {
    let first = ranges.first()?;
    let last = ranges.len() - 1;
    let with_semicolon = ranges
        .iter()
        .position(|range| file.source[*range].ends_with(';'))
        .unwrap_or(last);
    if with_semicolon > SCANNED_STATEMENTS_MAX {
        counts.limits_hit += 1;
    }
    let mut tried = first.start();
    for scanned in [with_semicolon, last].map(|x| x.min(SCANNED_STATEMENTS_MAX)) {
        let window = TextRange::new(first.start(), ranges.get(scanned)?.end());
        if window.end() <= tried {
            continue;
        }
        let found = statement_end(file, window, tried, scanned == last, counts);
        if found.is_some() {
            return found;
        }
        tried = window.end();
    }
    None
}

/// The shortest text from the start of `window` up to a `;` after `tried` that the parser reads
/// as one statement starting at the start of `window`. With `at_end`, the text up to the end of `window` counts too.
fn statement_end(
    file: &File,
    window: TextRange,
    tried: TextSize,
    at_end: bool,
    counts: &mut Counts,
) -> Option<TextRange> {
    let text = &file.source[window];
    let tokens = pgls_query::scan(text).ok()?.tokens;
    let mut ends = tokens
        .iter()
        .filter(|token| token.token == Token::Ascii59 as i32)
        .filter_map(|token| token.range())
        .map(|range| window.start() + range.end())
        .filter(|&end| end > tried)
        .collect::<Vec<_>>();
    if ends.len() > TRIED_SEMICOLONS_MAX {
        counts.limits_hit += 1;
        ends.truncate(TRIED_SEMICOLONS_MAX);
    }
    if at_end && !text.ends_with(';') {
        ends.push(window.end());
    }
    ends.into_iter()
        .map(|end| TextRange::new(window.start(), end))
        .find(|&candidate| {
            // The statement starts where the one of the splitter does, rather than after an
            // empty statement, e.g. a lone `;`.
            let text = &file.source[candidate];
            pgls_query::split_with_parser(text).is_ok_and(|statements| {
                matches!(statements.as_slice(), [statement] if statement.as_ptr() == text.as_ptr())
            })
        })
}

fn entry(file: &File, mismatch: &Mismatch) -> String {
    let mut entry = format!(
        "{}.sql:{}: the parser reads {}-{}, the splitter {}\n",
        file.name,
        location(file, mismatch.parser.start()),
        location(file, mismatch.parser.start()),
        location(file, mismatch.parser.end()),
        mismatch
            .splitter
            .iter()
            .map(|range| format!(
                "{}-{}",
                location(file, range.start()),
                location(file, range.end())
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for &range in &mismatch.splitter {
        entry.push_str(&format!(
            "  {:<8} {}\n",
            location(file, range.start()),
            excerpt(&file.source[range])
        ));
    }
    entry
}

fn location(file: &File, offset: TextSize) -> String {
    let (line, col) = file.line_col_at(offset);
    format!("{line}:{col}")
}

/// The statement on one line, shortened to [`REPORTED_CHARS_MAX`] characters.
fn excerpt(sql: &str) -> String {
    let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= REPORTED_CHARS_MAX {
        line
    } else {
        format!(
            "{}…",
            line.chars().take(REPORTED_CHARS_MAX).collect::<String>()
        )
    }
}
