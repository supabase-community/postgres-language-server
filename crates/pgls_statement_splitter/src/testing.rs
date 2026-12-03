//! The splitter compared with Postgres' parser and grammar, for the corpus check, the fuzz target
//! `splitter_vs_parser` and the sweeps over the regression statements.

use pgls_lexer::KeywordCategory;
use pgls_pretty_print::normalize_ast;
use pgls_query::protobuf::Token;
use pgls_query::{LrParser, NodeEnum};
use pgls_text_size::TextSize;

use crate::SplitResult;

/// The keywords at which the splitter starts a statement without a `;`, see `STATEMENT_STARTS`.
const STATEMENT_START_TOKENS: [Token; 7] = [
    Token::With,
    Token::Select,
    Token::Insert,
    Token::Update,
    Token::DeleteP,
    Token::Create,
    Token::Alter,
];

/// The most readings [`SplitResult::certain_cuts`] follows at once. A reading starts at a cut, and
/// readings that reach the same parser state merge, so there are about as many as statement
/// keywords in a row that could each start a statement; a text has a handful.
const READINGS_MAX: usize = 64;

impl SplitResult {
    /// Where the statements, each parsed on its own, first differ from the statements the parser
    /// reads from the whole of `sql`, or `None` if they agree or `sql` doesn't parse. A statement
    /// that doesn't parse on its own differs at its start, and statements of `sql` left over after
    /// the last one at the end of `sql`.
    pub fn parser_difference(&self, sql: &str) -> Option<TextSize> {
        // The statements of a text that parses, without locations.
        let statements = |sql: &str| -> Option<Vec<NodeEnum>> {
            let parsed = pgls_query::parse(sql).ok()?;
            Some(
                parsed
                    .protobuf
                    .stmts
                    .into_iter()
                    .filter_map(|raw| raw.stmt?.node)
                    .map(|mut node| {
                        normalize_ast(&mut node);
                        node
                    })
                    .collect(),
            )
        };
        let whole = statements(sql)?;
        let mut whole = whole.iter();
        for &range in &self.ranges {
            let Some(pieces) = sql
                .get(std::ops::Range::<usize>::from(range))
                .and_then(statements)
            else {
                return Some(range.start());
            };
            if !pieces.iter().all(|piece| whole.next() == Some(piece)) {
                return Some(range.start());
            }
        }
        whole.next().map(|_| TextSize::of(sql))
    }

    /// Whether the splitter cut `sql` without a `;` where a complete statement is followed by one
    /// starting with a keyword: the missing-semicolon recovery that is by design, even where
    /// Postgres reads the keyword as a bare column label, like in `select 1 select;` or `select x
    /// abort`. [`SplitResult::parser_difference`] reports such a cut.
    pub fn has_bare_label_cut(&self, sql: &str) -> bool {
        self.ranges.windows(2).any(|pair| {
            let [before, after] = pair else {
                return false;
            };
            let (Some(before), Some(after)) = (
                sql.get(std::ops::Range::<usize>::from(*before)),
                sql.get(std::ops::Range::<usize>::from(*after)),
            ) else {
                return false;
            };
            let word = after
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            !before.ends_with(';')
                && KeywordCategory::of(&word.to_ascii_lowercase()).is_some()
                && pgls_query::parse(before).is_ok()
        })
    }

    /// The start of a statement that Postgres' grammar forces and the splitter misses: a
    /// statement keyword before which every reading of `sql` as complete statements cuts, see
    /// [`SplitResult::certain_cuts`], but no statement of the splitter starts. `None` if there's
    /// none, and for text with COPY data, which Postgres doesn't scan.
    ///
    /// This is exact: a statement keyword where every reading cuts can only continue a statement
    /// that doesn't parse. It says nothing about text with no such reading, e.g. a half-written
    /// statement, where where to cut is recovery policy. Its counterpart for text that parses as a
    /// whole, which has a reading without any cut, is [`SplitResult::parser_difference`].
    pub fn missed_cut(&self, sql: &str) -> Option<TextSize> {
        if !self.copy_data.is_empty() {
            return None;
        }
        Self::certain_cuts(sql).into_iter().find(|&start| {
            self.ranges
                .binary_search_by_key(&start, |range| range.start())
                .is_err()
        })
    }

    /// The statement keywords of `sql` at which every reading of it as complete statements cuts,
    /// by their start, or none if there's no such reading. A reading cuts `sql` into statements
    /// that each parse, at a `;` or before one of [`STATEMENT_START_TOKENS`], like the splitter
    /// does where a `;` is missing.
    ///
    /// The readings are followed together, token by token, with [`LrParser`]: a reading whose
    /// statement so far parses can cut before a statement keyword, which starts another reading,
    /// and a reading that hits a syntax error ends. Readings in the same parser state go on
    /// alike, so they merge, keeping the cuts they share. Cost: O(tokens × readings), at most
    /// [`READINGS_MAX`] readings.
    fn certain_cuts(sql: &str) -> Vec<TextSize> {
        let Some(tokens) = LrParser::tokens(sql) else {
            return Vec::new();
        };
        // The readings, each with the cuts that all of its ways to its state share, by token.
        let mut readings: Vec<(LrParser, Vec<usize>)> = vec![(LrParser::new(), Vec::new())];
        let mut previous = None;
        for (index, &(token, _)) in tokens.iter().enumerate() {
            let mut cut: Option<Vec<usize>> = None;
            if previous.is_some_and(|previous| previous != Token::Ascii59)
                && STATEMENT_START_TOKENS.contains(&token)
            {
                for (parser, cuts) in &readings {
                    if parser.can_end() {
                        let shared = cut.get_or_insert_with(|| cuts.clone());
                        shared.retain(|cut| cuts.binary_search(cut).is_ok());
                    }
                }
            }
            previous = Some(token);
            readings.retain_mut(|(parser, _)| parser.push(token));
            if let Some(mut cuts) = cut {
                let mut parser = LrParser::new();
                if parser.push(token) {
                    cuts.push(index);
                    readings.push((parser, cuts));
                }
            }
            let mut merged: Vec<(LrParser, Vec<usize>)> = Vec::with_capacity(readings.len());
            for (parser, cuts) in readings {
                match merged.iter_mut().find(|(other, _)| *other == parser) {
                    Some((_, shared)) => shared.retain(|cut| cuts.binary_search(cut).is_ok()),
                    None => merged.push((parser, cuts)),
                }
            }
            readings = merged;
            if readings.len() > READINGS_MAX {
                tracing::warn!(
                    "certain_cuts: more than {READINGS_MAX} readings at once, no cut is certain"
                );
                return Vec::new();
            }
        }
        let mut certain: Option<Vec<usize>> = None;
        for (parser, cuts) in &readings {
            if parser.can_end() {
                let shared = certain.get_or_insert_with(|| cuts.clone());
                shared.retain(|cut| cuts.binary_search(cut).is_ok());
            }
        }
        certain
            .unwrap_or_default()
            .into_iter()
            .filter_map(|index| Some(tokens.get(index)?.1.start()))
            .collect()
    }
}
