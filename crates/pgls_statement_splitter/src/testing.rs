//! The splitter compared with Postgres' parser and grammar, for the corpus check, the fuzz target
//! `splitter_vs_parser` and the sweeps over the regression statements, and the PL/pgSQL splitter
//! with PL/pgSQL's parse tree.

use std::cell::Cell;

use pgls_lexer::{KeywordCategory, Lexed, Lexer, SyntaxKind};
use pgls_query::Identifier;
use pgls_query::protobuf::{PLpgSqlFunction, Token, p_lpg_sql_datum, p_lpg_sql_stmt::Node};
use pgls_query::{LrParser, NodeEnum};
use pgls_text_size::{TextRange, TextSize};

use crate::SplitResult;
use crate::plpgsql::{
    PlpgsqlDeclarationKind, PlpgsqlPieceKind, PlpgsqlSplit, PlpgsqlStatementKind,
};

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

/// Why [`SplitResult::parser_difference`] or [`SplitResult::missed_cut`] doesn't compare the
/// splitter's statements of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Uncompared {
    /// The parser rejects the text psql sends, so [`SplitResult::parser_difference`] has no
    /// statements to compare with; [`SplitResult::missed_cut`] compares such a text.
    Rejected,
    /// COPY data, which [`SplitResult::missed_cut`] reads as SQL.
    CopyData,
    /// COPY data out of the text or off its char boundaries, which only a text other than the one
    /// that was split has.
    CopyDataOffText,
    /// Text that [`SplitResult::missed_cut`] can't read as complete statements, e.g. a
    /// half-written statement, so no cut is forced.
    NoCompleteReading,
    /// Text with more readings at once than [`SplitResult::missed_cut`] follows, see
    /// [`SplitResult::certain_cuts`].
    TooManyReadings,
}

/// What [`crate::split`] asks of Postgres' parser: the parses, and the bytes they parse in all,
/// and the bytes it normalizes for them, see `ParseVerdicts`. The recovery of a range the parser
/// rejects splits it again and again, and a parse costs about its length, so tests bound the bytes
/// per byte of text. Normalizing lexes the text, which costs more than a rejected parse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseCost {
    pub parses: usize,
    pub bytes: usize,
    pub normalized_bytes: usize,
}

thread_local! {
    /// The parses of the [`crate::split`] that [`ParseCost::of_split`] runs on this thread.
    static PARSE_COST: Cell<ParseCost> = const {
        Cell::new(ParseCost {
            parses: 0,
            bytes: 0,
            normalized_bytes: 0,
        })
    };
}

impl ParseCost {
    /// Splits `sql`, and counts the parses.
    pub fn of_split(sql: &str) -> (SplitResult, ParseCost) {
        PARSE_COST.set(ParseCost::default());
        let result = crate::split(sql);
        (result, PARSE_COST.take())
    }

    /// Counts a parse of `fragment`.
    pub(crate) fn count(fragment: &str) {
        let cost = PARSE_COST.get();
        PARSE_COST.set(ParseCost {
            parses: cost.parses + 1,
            bytes: cost.bytes + fragment.len(),
            ..cost
        });
    }

    /// Counts the normalization of `text`.
    pub(crate) fn count_normalized(text: &str) {
        let cost = PARSE_COST.get();
        PARSE_COST.set(ParseCost {
            normalized_bytes: cost.normalized_bytes + text.len(),
            ..cost
        });
    }
}

/// The tokens of a text by kind and range, without whitespace, which the lexer oracles compare:
/// [`SplitResult::lexer_difference`] and [`PlpgsqlSplit::lexer_difference`].
struct Tokens(Vec<(SyntaxKind, TextRange)>);

impl Tokens {
    /// The tokens of `lexed`, shifted by `offset`.
    fn of(lexed: &Lexed, offset: TextSize) -> Self {
        Tokens(
            (0..lexed.len())
                .map(|index| (lexed.kind(index), lexed.range(index) + offset))
                .filter(|(kind, _)| {
                    *kind == SyntaxKind::COMMENT || !(kind.is_trivia() || *kind == SyntaxKind::EOF)
                })
                .collect(),
        )
    }

    /// Where `other` first differs from the tokens of `self` that start in `range`, in a token's
    /// kind or range, or `None` if they agree.
    fn difference(&self, range: TextRange, other: &Tokens) -> Option<TextSize> {
        let first = self
            .0
            .partition_point(|(_, token)| token.start() < range.start());
        let in_range = self
            .0
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|(_, token)| token.start() < range.end());
        let mut other = other.0.iter();
        for token in in_range {
            match other.next() {
                Some(other) if other == token => {}
                Some((_, other)) => return Some(other.start().min(token.1.start())),
                None => return Some(token.1.start()),
            }
        }
        other.next().map(|(_, other)| other.start())
    }
}

impl SplitResult {
    /// Where the statements, each parsed on its own, first differ from the statements the parser
    /// reads from the whole of `sql`, or `None` if they agree, or why they aren't compared. A
    /// statement that doesn't parse on its own differs at its start, and statements of `sql` left
    /// over after the last one at the end of `sql`. The statements are compared after
    /// `normalize`, which clears their locations, like `pgls_pretty_print::normalize_ast`.
    ///
    /// The parser reads the text psql sends: without the COPY data, which psql sends as rows.
    pub fn parser_difference(
        &self,
        sql: &str,
        normalize: impl Fn(&mut NodeEnum),
    ) -> Result<Option<TextSize>, Uncompared> {
        let mut sent = sql.as_bytes().to_vec();
        for &range in &self.copy_data {
            let data = sent
                .get_mut(std::ops::Range::<usize>::from(range))
                .ok_or(Uncompared::CopyDataOffText)?;
            for byte in data {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
        }
        // Only whole chars became spaces, unless the COPY data is off the char boundaries.
        let sent = String::from_utf8(sent).map_err(|_| Uncompared::CopyDataOffText)?;
        let sql = sent.as_str();
        // The statements of a text that parses, normalized.
        let statements = |sql: &str| -> Option<Vec<NodeEnum>> {
            let parsed = pgls_query::parse(sql).ok()?;
            Some(
                parsed
                    .protobuf
                    .stmts
                    .into_iter()
                    .filter_map(|raw| raw.stmt?.node)
                    .map(|mut node| {
                        normalize(&mut node);
                        node
                    })
                    .collect(),
            )
        };
        let whole = statements(sql).ok_or(Uncompared::Rejected)?;
        let mut whole = whole.iter();
        for &range in &self.ranges {
            let Some(pieces) = sql
                .get(std::ops::Range::<usize>::from(range))
                .and_then(statements)
            else {
                return Ok(Some(range.start()));
            };
            if !pieces.iter().all(|piece| whole.next() == Some(piece)) {
                return Ok(Some(range.start()));
            }
        }
        Ok(whole.next().map(|_| TextSize::of(sql)))
    }

    /// Where a statement lexed on its own without COPY data, as the crates that take a statement
    /// lex it (`Lexer::without_copy_data`), first differs from the tokens of the whole of `sql` in
    /// its range, see [`Tokens::difference`], or `None` if every statement agrees. A statement
    /// holds no COPY data, but a lex of its text that looks for some can find it: after a
    /// `COPY … FROM STDIN;` that psql doesn't start in the whole text, e.g. after an unclosed
    /// `(`. Cost: a lex of `sql` and one of each statement.
    pub fn lexer_difference(&self, sql: &str) -> Option<TextSize> {
        let whole = Tokens::of(&Lexer::file(sql).lex(), 0.into());
        self.ranges.iter().find_map(|&range| {
            let Some(text) = sql.get(std::ops::Range::<usize>::from(range)) else {
                return Some(range.start());
            };
            let alone = Tokens::of(&Lexer::without_copy_data(text).lex(), range.start());
            whole.difference(range, &alone)
        })
    }

    /// Whether the splitter cut `sql` without a `;` where a complete statement is followed by one
    /// starting with a keyword: the missing-semicolon recovery that is by design, even where
    /// Postgres reads the keyword as a bare column label, like in `select 1 select;` or `select x
    /// abort`. [`SplitResult::parser_difference`] reports such a cut.
    pub fn has_bare_label_cut(&self, sql: &str) -> bool {
        self.bare_label_cuts(sql).next().is_some()
    }

    /// The starts of the statements after the cuts of [`SplitResult::has_bare_label_cut`].
    fn bare_label_cuts<'a>(&'a self, sql: &'a str) -> impl Iterator<Item = TextSize> + 'a {
        self.ranges.windows(2).filter_map(|pair| {
            let [before, after] = pair else {
                return None;
            };
            let before_text = sql.get(std::ops::Range::<usize>::from(*before))?;
            let after_text = sql.get(std::ops::Range::<usize>::from(*after))?;
            let word = after_text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            (!before_text.ends_with(';')
                && KeywordCategory::of(&word.to_ascii_lowercase()).is_some()
                && pgls_query::parse(before_text).is_ok())
            .then_some(after.start())
        })
    }

    /// The start of a statement that Postgres' grammar forces and the splitter misses: a
    /// statement keyword before which every reading of `sql` as complete statements cuts, see
    /// [`SplitResult::certain_cuts`], but no statement of the splitter starts, or `None` if
    /// there's none, or why not. Text with COPY data, which Postgres doesn't scan, isn't compared,
    /// nor text with no reading or too many, see [`SplitResult::certain_cuts`], unless another of
    /// its parts between the bare-label cuts below has a missed cut.
    ///
    /// This is exact: a statement keyword where every reading cuts can only continue a statement
    /// that doesn't parse. It says nothing about text with no such reading, e.g. a half-written
    /// statement, or one that only an action of `gram.y` rejects, where where to cut is recovery
    /// policy: [`Uncompared::NoCompleteReading`]. Its counterpart for text that parses as a whole,
    /// which has a reading without any cut, is [`SplitResult::parser_difference`].
    ///
    /// The splitter cuts before a statement keyword after a complete statement by design, even
    /// where Postgres reads it as a bare column label, see [`SplitResult::has_bare_label_cut`]. So
    /// the readings are those of the text between such cuts, e.g. of `SELECT,I ALL SELECT` in
    /// `SELECT g SELECT,I ALL SELECT`, which has none, rather than `SELECT g AS select, i AS all`
    /// and `SELECT`.
    pub fn missed_cut(&self, sql: &str) -> Result<Option<TextSize>, Uncompared> {
        if !self.copy_data.is_empty() {
            return Err(Uncompared::CopyData);
        }
        let mut uncompared = None;
        let mut from = TextSize::from(0);
        for to in self
            .bare_label_cuts(sql)
            .chain(std::iter::once(TextSize::of(sql)))
        {
            let part = sql
                .get(usize::from(from)..usize::from(to))
                .unwrap_or_default();
            let offset = from;
            from = to;
            let cuts = match Self::certain_cuts(part, READINGS_MAX) {
                Ok(cuts) => cuts,
                Err(reason) => {
                    uncompared.get_or_insert(reason);
                    continue;
                }
            };
            let missed = cuts.into_iter().map(|start| start + offset).find(|&start| {
                self.ranges
                    .binary_search_by_key(&start, |range| range.start())
                    .is_err()
            });
            if missed.is_some() {
                return Ok(missed);
            }
        }
        uncompared.map_or(Ok(None), Err)
    }

    /// Whether some reading of `sql` as complete statements, see [`SplitResult::certain_cuts`],
    /// is one Postgres' parser accepts: `sql` has a part that [`SplitResult::missed_cut`] checks
    /// if the splitter makes no bare-label cut in it, and parses if the reading has no cut. The
    /// fuzz target `splitter_vs_parser` keeps the mutations that have one. Cost: that of
    /// [`SplitResult::certain_cuts`].
    pub fn has_complete_reading(sql: &str) -> bool {
        Self::certain_cuts(sql, READINGS_MAX).is_ok()
    }

    /// The statement keywords of `sql` at which every reading of it as complete statements cuts,
    /// by their start, or why none is certain: there's no such reading
    /// ([`Uncompared::NoCompleteReading`]), or more than `readings_max` at once
    /// ([`Uncompared::TooManyReadings`]). A reading cuts `sql` into statements that each parse,
    /// at a `;` or before one of [`STATEMENT_START_TOKENS`], like the splitter does where a `;`
    /// is missing.
    ///
    /// The readings are followed together, token by token, with [`LrParser`]: a reading whose
    /// statement so far parses can cut before a statement keyword, which starts another reading,
    /// and a reading that hits a syntax error ends. Readings in the same parser state go on
    /// alike, so they merge, keeping the cuts they share. Cost: O(tokens × readings), at most
    /// `readings_max` readings, [`READINGS_MAX`] in [`SplitResult::missed_cut`].
    ///
    /// [`LrParser`] doesn't run the actions of `gram.y`, so it accepts statements that one of them
    /// rejects, like the role option `_` in `ALTER USER u _`. The cuts are certain only if
    /// Postgres' parser accepts the statements of one of the readings, actions included; then
    /// every reading it accepts is among the readings and has the cuts.
    fn certain_cuts(sql: &str, readings_max: usize) -> Result<Vec<TextSize>, Uncompared> {
        let tokens = LrParser::tokens(sql).ok_or(Uncompared::NoCompleteReading)?;
        // The readings, each with the cuts that all of its ways to its state share, and the cuts
        // of one of these ways, by token.
        let mut readings: Vec<(LrParser, Vec<usize>, Vec<usize>)> =
            vec![(LrParser::new(), Vec::new(), Vec::new())];
        let mut previous = None;
        for (index, &(token, _)) in tokens.iter().enumerate() {
            let mut cut: Option<(Vec<usize>, Vec<usize>)> = None;
            if previous.is_some_and(|previous| previous != Token::Ascii59)
                && STATEMENT_START_TOKENS.contains(&token)
            {
                for (parser, cuts, way) in &readings {
                    if parser.can_end() {
                        let (shared, _) = cut.get_or_insert_with(|| (cuts.clone(), way.clone()));
                        shared.retain(|cut| cuts.binary_search(cut).is_ok());
                    }
                }
            }
            previous = Some(token);
            readings.retain_mut(|(parser, _, _)| parser.push(token));
            if let Some((mut cuts, mut way)) = cut {
                let mut parser = LrParser::new();
                if parser.push(token) {
                    cuts.push(index);
                    way.push(index);
                    readings.push((parser, cuts, way));
                }
            }
            let mut merged: Vec<(LrParser, Vec<usize>, Vec<usize>)> =
                Vec::with_capacity(readings.len());
            for (parser, cuts, way) in readings {
                match merged.iter_mut().find(|(other, _, _)| *other == parser) {
                    Some((_, shared, _)) => shared.retain(|cut| cuts.binary_search(cut).is_ok()),
                    None => merged.push((parser, cuts, way)),
                }
            }
            readings = merged;
            if readings.len() > readings_max {
                return Err(Uncompared::TooManyReadings);
            }
        }
        let start = |index: usize| Some(tokens.get(index)?.1.start());
        // Whether Postgres' parser accepts the statements of a way that cuts before the tokens
        // `way`.
        let accepted = |way: &[usize]| {
            let mut from = TextSize::from(0);
            way.iter()
                .filter_map(|&index| start(index))
                .chain(std::iter::once(TextSize::of(sql)))
                .all(|to| {
                    let statements = sql.get(usize::from(from)..usize::from(to));
                    from = to;
                    statements.is_some_and(|statements| pgls_query::parse(statements).is_ok())
                })
        };
        let mut certain: Option<Vec<usize>> = None;
        let mut parsed = false;
        for (parser, cuts, way) in &readings {
            if parser.can_end() {
                let shared = certain.get_or_insert_with(|| cuts.clone());
                shared.retain(|cut| cuts.binary_search(cut).is_ok());
                parsed = parsed || accepted(way);
            }
        }
        if !parsed {
            return Err(Uncompared::NoCompleteReading);
        }
        Ok(certain
            .unwrap_or_default()
            .into_iter()
            .filter_map(start)
            .collect())
    }
}

impl PlpgsqlSplit {
    /// Where the tokens of the split, which its pieces are read from, first differ from those of
    /// `body` lexed like PL/pgSQL's scanner reads it, without COPY data
    /// (`Lexer::without_copy_data`), see [`Tokens::difference`], or `None` if they agree. A lex
    /// that looks for COPY data reads the lines after a `COPY … FROM STDIN;` in the body as one
    /// token, up to a `\.` line (#1827). Cost: a lex of `body`.
    pub fn lexer_difference(&self, body: &str) -> Option<TextSize> {
        let split = Tokens(
            self.tokens
                .iter()
                .map(|token| (token.kind, token.range))
                .collect(),
        );
        Tokens::of(&Lexer::without_copy_data(body).lex(), 0.into())
            .difference(TextRange::up_to(TextSize::of(body)), &split)
    }

    /// Where the statements and declarations differ from `function`, the tree libpg_query
    /// compiled from `body`, one line each: the statements of [`PLpgSqlFunction::statements`]
    /// with a line, by kind and line, and the variables that the `DECLARE` section of each block
    /// declares (`initvarnos`), by name and line, see [`Self::tree_statements`]. The oracle of
    /// the regression tests.
    pub fn tree_differences(&self, body: &str, function: &PLpgSqlFunction) -> Vec<String> {
        let wrapped = function
            .action
            .as_ref()
            .is_some_and(|action| action.lineno == 0);
        let line = |offset: TextSize| {
            1 + body
                .get(..usize::from(offset))
                .map_or(0, |before| before.matches('\n').count())
        };
        let mut differences = Vec::new();

        let tree: Vec<(PlpgsqlStatementKind, usize)> = function
            .statements()
            .filter(|stmt| stmt.lineno() > 0)
            .filter_map(|stmt| {
                Some((
                    PlpgsqlStatementKind::of(stmt)?,
                    usize::try_from(stmt.lineno()).ok()?,
                ))
            })
            .collect();
        let statements: Vec<(PlpgsqlStatementKind, usize)> = self
            .tree_statements(function)
            .filter_map(|(index, at)| match self.pieces.get(index)?.kind {
                PlpgsqlPieceKind::Statement(kind) => Some((kind, line(at))),
                _ => None,
            })
            .collect();
        if tree != statements {
            let at = tree
                .iter()
                .zip(&statements)
                .position(|(tree, split)| tree != split)
                .unwrap_or(tree.len().min(statements.len()));
            differences.push(format!(
                "statement {at}: {:?} in the tree, {:?} split ({} and {} statements)",
                tree.get(at),
                statements.get(at),
                tree.len(),
                statements.len()
            ));
        }

        let blocks = function.action.iter().skip(usize::from(wrapped)).chain(
            function.statements().filter_map(|stmt| match &stmt.node {
                Some(Node::StmtBlock(block)) => Some(block),
                _ => None,
            }),
        );
        let tree: Vec<Vec<(String, usize)>> = blocks
            .map(|block| {
                block
                    .initvarnos
                    .iter()
                    .filter_map(|&dno| {
                        let datum = function.datums.get(usize::try_from(dno).ok()?)?;
                        let (name, lineno) = match datum.node.as_ref()? {
                            p_lpg_sql_datum::Node::Var(var) => (&var.refname, var.lineno),
                            p_lpg_sql_datum::Node::Rec(rec) => (&rec.refname, rec.lineno),
                            _ => return None,
                        };
                        Some((name.clone(), usize::try_from(lineno).ok()?))
                    })
                    .collect()
            })
            .collect();
        let declarations: Vec<Vec<(String, usize)>> = self
            .pieces
            .iter()
            .enumerate()
            .filter(|(_, piece)| {
                piece.kind == PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block)
            })
            .map(|(block, _)| {
                self.declarations
                    .iter()
                    .filter(|declaration| {
                        matches!(
                            declaration.kind,
                            PlpgsqlDeclarationKind::Variable
                                | PlpgsqlDeclarationKind::Cursor
                                | PlpgsqlDeclarationKind::CursorArgument
                        ) && self
                            .pieces
                            .get(declaration.piece)
                            .is_some_and(|piece| piece.parent == Some(block))
                    })
                    .map(|declaration| {
                        let name = body
                            .get(std::ops::Range::<usize>::from(declaration.name))
                            .unwrap_or_default();
                        (Identifier::new(name).name(), line(declaration.name.start()))
                    })
                    .collect()
            })
            .collect();
        if tree != declarations {
            differences.push(format!(
                "declarations: {tree:?} in the tree, {declarations:?} split"
            ));
        }
        differences
    }
}

#[cfg(test)]
mod tests {
    use pgls_pretty_print::normalize_ast;
    use pgls_text_size::{TextRange, TextSize};

    use super::{READINGS_MAX, Uncompared};
    use crate::{SplitResult, split};

    /// `ALTER USER u _` only fails in an action of `gram.y`, which rejects the role option `_`,
    /// so no reading of `SELECT ALTER USER u _` parses and no cut is certain. With a role option
    /// Postgres knows, the cut before `ALTER` is. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn no_certain_cut_before_a_statement_an_action_rejects() {
        assert_eq!(
            SplitResult::certain_cuts("SELECT ALTER USER u LOGIN", READINGS_MAX),
            Ok(vec![TextSize::from(7)])
        );
        assert_eq!(
            SplitResult::certain_cuts("SELECT ALTER USER u _", READINGS_MAX),
            Err(Uncompared::NoCompleteReading)
        );
        let sql = "SELECT ALTER USER E _";
        assert_eq!(
            split(sql).missed_cut(sql),
            Err(Uncompared::NoCompleteReading)
        );
    }

    /// A reading may cut before a statement keyword, and Postgres' parser accepts it.
    #[test]
    fn complete_readings() {
        for (sql, reading) in [
            ("select 1; select 2", true),
            ("select 1 select 2", true),
            ("SELECT ALTER USER u LOGIN", true),
            ("SELECT ALTER USER u _", false),
            ("select 1;\nselect from where", false),
            ("selecj 1", false),
            ("select 'a", false),
        ] {
            assert_eq!(SplitResult::has_complete_reading(sql), reading, "{sql:?}");
        }
    }

    /// The splitter cuts before the second `SELECT` by design, though Postgres reads it as a bare
    /// column label, so it reads `SELECT,I ALL SELECT` on its own, which has no reading and no
    /// cut that is certain. Postgres' reading, `SELECT g AS select, i AS all` and `SELECT`, would
    /// cut before the last `SELECT`. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn readings_after_a_bare_label_cut() {
        for sql in [
            "SELECT g\nSELECT,I ALL\nSELECT",
            "SELECT-S SELECT,d ALL SELECT",
        ] {
            assert_eq!(
                SplitResult::certain_cuts(sql, READINGS_MAX).map(|cuts| cuts.len()),
                Ok(1),
                "{sql:?}"
            );
            assert_eq!(
                split(sql).missed_cut(sql),
                Err(Uncompared::NoCompleteReading),
                "{sql:?}"
            );
        }
        // A cut that is certain in the text after such a cut is still reported.
        let sql = "SELECT g SELECT x FROM t SELECT";
        let mut result = split(sql);
        result.ranges = vec![
            TextRange::new(0.into(), 8.into()),
            TextRange::new(9.into(), TextSize::of(sql)),
        ];
        assert_eq!(result.missed_cut(sql), Ok(Some(TextSize::from(25))));
    }

    /// After a `select (` that isn't closed, psql starts no statement at the `COPY`, so the whole
    /// text has no COPY data; a lex of the function alone that looks for COPY data reads its
    /// tokens after `copy t from stdin;` as data (#1821).
    #[test]
    fn statements_lex_to_the_tokens_of_the_whole_text() {
        let sql = "select (\n\ncreate function f() returns void language sql begin atomic \
                   select 1; copy t from stdin;\nselect :x, '\n\\.\n'; end;\n";
        let result = split(sql);
        assert_eq!(result.ranges.len(), 2);
        assert_eq!(result.lexer_difference(sql), None);
        // A statement that starts in the middle of a token differs at its start.
        let mut result = split(sql);
        result.ranges = vec![TextRange::new(1.into(), 8.into())];
        assert_eq!(result.lexer_difference(sql), Some(TextSize::from(1)));
    }

    /// psql sends the rows after `COPY … FROM STDIN` as data, so Postgres never reads them as
    /// SQL. A quote opened in a row and closed after the `\.` makes the whole text parse, with
    /// the rows and the `\.` in a string, but not the text psql sends, which isn't compared.
    /// Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn parser_difference_without_copy_data() {
        // The statements around COPY data are still compared. Neither has a location that
        // differs between the statement and the whole text.
        let sql = "copy t from stdin;\n1\n\\.\ndiscard all;\n";
        assert_eq!(split(sql).parser_difference(sql, |_| {}), Ok(None));
        let mut result = split(sql);
        result.ranges.truncate(1);
        assert_eq!(
            result.parser_difference(sql, |_| {}),
            Ok(Some(TextSize::of(sql)))
        );
    }

    /// A quote opened in COPY data that would only close in the statement after the `\.` doesn't
    /// hide that statement from the parser: the text psql sends parses and is compared.
    #[test]
    fn statements_after_copy_data_with_an_open_quote_are_compared() {
        for row in ["'a", "E'a", "B'0", "$$a", "\"a", "/*a"] {
            let sql =
                format!("copy t from stdin;\n{row}\n\\.\nselect 'b', $$c$$ as \"d\" /* e */;\n");
            assert_eq!(
                split(&sql).parser_difference(&sql, normalize_ast),
                Ok(None),
                "{sql:?}"
            );
        }
    }

    /// Why the oracles don't compare a text, one row per reason.
    #[test]
    fn uncompared_texts() {
        // The close of the quote opened in the COPY data is all psql sends of it.
        let open_after_copy_data = "copy t from stdin;\nselect 'a\n\\.\n';\n";
        let copy_data = "copy t from stdin;\n1\n\\.\nselect 1;\n";
        for (row, (found, uncompared)) in [
            (
                split("select 'a").parser_difference("select 'a", normalize_ast),
                Uncompared::Rejected,
            ),
            (
                split(open_after_copy_data).parser_difference(open_after_copy_data, normalize_ast),
                Uncompared::Rejected,
            ),
            (split(copy_data).missed_cut(copy_data), Uncompared::CopyData),
            (
                split("select (").missed_cut("select ("),
                Uncompared::NoCompleteReading,
            ),
            // `SELECT ALTER` is read both as one statement and as two; no text found has more
            // than `READINGS_MAX` readings at once.
            (
                SplitResult::certain_cuts("SELECT ALTER USER u LOGIN", 1).map(|_| None),
                Uncompared::TooManyReadings,
            ),
            (
                split(copy_data).parser_difference("select 1", normalize_ast),
                Uncompared::CopyDataOffText,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(found, Err(uncompared), "row {row}");
        }
    }
}
