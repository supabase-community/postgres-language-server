//! Postgres Statement Splitter
//!
//! This crate provides a function to split a SQL source string into individual statements.
mod change;
pub mod diagnostics;
pub mod plpgsql;
mod splitter;
#[cfg(feature = "testing")]
mod testing;

pub use change::TextChange;
use diagnostics::SplitDiagnostic;
use pgls_lexer::{
    Lexed, Lexer, NamedParameterConversion, SyntaxKind, convert_to_positional_params,
};
use pgls_text_size::{TextRange, TextSize};
use splitter::{HoldBack, SplitResult as PassResult, Splitter, TRIVIA_TOKENS, source};
#[cfg(feature = "testing")]
pub use testing::{ParseCost, Uncompared};

#[derive(Debug, Clone, PartialEq)]
pub struct SplitResult {
    pub ranges: Vec<TextRange>,
    /// The errors of the lexer, ordered by position, then those of the splitter, by statement.
    pub errors: Vec<SplitDiagnostic>,
    /// How many of the `errors` come from the lexer.
    lex_errors: usize,
    /// The ranges of the COPY data blocks.
    copy_data: Vec<TextRange>,
    /// The offsets of the `;` that don't end psql's statement, in a `BEGIN … END` block of a
    /// function or procedure, ordered, see [`Lexed::block_semicolons`]. The lexer isn't fresh
    /// after one, see [`SplitResult::fresh_lexer_start`]. Empty if the text holds no COPY data,
    /// see [`SplitResult::has_copy_end`], since then they don't change how it lexes.
    block_semicolons: Vec<TextSize>,
    /// The starts of the statements that the recovery cut out of a longer range of the first
    /// pass, at a blank line or a statement keyword, ordered. Whether and where the recovery cuts
    /// depends on the whole range, so [`split_edited`] doesn't split a part of it on its own.
    recovered_starts: Vec<TextSize>,
    /// Per statement of `ranges`, its parentheses that don't match in it. Whether a `(` is closed
    /// depends on all the text after it, see [`Splitter::parenthesis`], so [`split_edited`]
    /// checks with them that the region matches parentheses with the text around it as before.
    paren_signatures: Vec<ParenSignature>,
    /// Per statement of `ranges`, whether a meta-command comes between it and the statement
    /// before it. The lexer counts parentheses up to it to tell COPY data, like psql, see
    /// [`SplitResult::lexer_parens`].
    after_meta_command: Vec<bool>,
    /// Whether a line of the text is `\.`, without which there's no COPY data in it, see
    /// [`Lexer::has_copy_end`]. A change that [`split_edited`] splits incrementally keeps such
    /// lines, see [`split_region`], so it takes this from `previous`.
    has_copy_end: bool,
}

/// The parentheses of a text that don't match in it: `close` times `)`, then `open` times `(`.
/// The signature of two texts one after the other is that of the first [`ParenSignature::then`]
/// that of the second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ParenSignature {
    close: u32,
    open: u32,
}

impl ParenSignature {
    /// What a meta-command does to the parentheses that the lexer counts: it closes all of them,
    /// see [`SplitResult::lexer_parens`].
    const META_COMMAND: Self = Self {
        close: u32::MAX,
        open: 0,
    };

    /// The signature of this text followed by `next`: the `)` of `next` close the `(` of this
    /// one, the innermost first.
    fn then(self, next: Self) -> Self {
        let matched = self.open.min(next.close);
        Self {
            close: self.close.saturating_add(next.close - matched),
            open: (self.open - matched) + next.open,
        }
    }

    /// The signature of the texts of `signatures`, one after the other.
    fn fold(signatures: &[Self]) -> Self {
        signatures
            .iter()
            .fold(Self::default(), |folded, &next| folded.then(next))
    }
}

/// Splits `sql` into the ranges of the statements it contains.
///
/// Statements are delimited by `;` and by the statement starts the splitter
/// knows about. A blank line is *not* a statement boundary, unless splitting on
/// it is the only reading that makes sense: either the fragment does not parse
/// as a whole, or it does but splitting it yields several statements that are
/// each valid on their own — which is what a missing `;` looks like. The
/// elements of a `CREATE SCHEMA` are such statements too, so a schema that has
/// elements before the blank line is kept whole. Nor is it one where the fragment
/// is statements that each parse once it's cut at the statement keywords it holds
/// back, e.g. `SELECT` and `DELETE FROM t RETURNING x` with a blank line before
/// `RETURNING`.
///
/// That keeps error recovery working while typing, without cutting valid SQL in
/// two just because it is formatted across a blank line.
pub fn split(sql: &str) -> SplitResult {
    let lexed = Lexer::file(sql).lex();
    let mut coarse = split_pass(&lexed, false, HoldBack::All, None);

    // Resolved to text ranges up front so each one can be attributed to the
    // fragment that contains it. There is normally none at all.
    let coarse_errors: Vec<(TextRange, String)> = std::mem::take(&mut coarse.errors)
        .into_iter()
        .map(|err| (lexed.range(err.token), err.msg))
        .collect();
    let mut blank_lines = lexed.has_blank_line().then(|| {
        (0..lexed.len().saturating_sub(1))
            .filter(|&idx| {
                lexed.kind(idx) == SyntaxKind::LINE_ENDING && lexed.line_ending_count(idx) >= 2
            })
            .map(|idx| lexed.range(idx))
            .peekable()
    });

    let errors: Vec<SplitDiagnostic> = lexed.errors().into_iter().map(Into::into).collect();
    let has_copy_end = Lexer::has_copy_end(sql);
    let mut result = SplitResult {
        ranges: Vec::with_capacity(coarse.ranges.len()),
        lex_errors: errors.len(),
        errors,
        copy_data: lexed.copy_data().collect(),
        block_semicolons: if has_copy_end {
            lexed.block_semicolons().collect()
        } else {
            Vec::new()
        },
        has_copy_end,
        recovered_starts: Vec::new(),
        paren_signatures: Vec::new(),
        after_meta_command: Vec::new(),
    };
    let coarse_starts: Vec<TextSize> = coarse.ranges.iter().map(|range| range.start()).collect();

    for range in std::mem::take(&mut coarse.ranges) {
        let contains_blank_line = blank_lines.as_mut().is_some_and(|blank_lines| {
            while blank_lines
                .next_if(|blank_line| blank_line.end() <= range.start())
                .is_some()
            {}

            blank_lines
                .peek()
                .is_some_and(|blank_line| range.contains_range(*blank_line))
        });
        let holds_back = coarse.holds_back(range);

        // The two passes differ only in how they treat a blank line, so a
        // fragment without one would come back from the recovery pass
        // byte-identical, errors included. Nothing to ask PostgreSQL about.
        if !contains_blank_line {
            if holds_back {
                // The recovery of the range asks the parser about the same pieces of it again and
                // again.
                let lexed = Lexer::without_copy_data(&sql[range]).lex();
                let mut verdicts = ParseVerdicts::new(range, &lexed);
                if !verdicts.parses(range, &sql[range])
                    && result.push_split_at_operand_keywords(
                        sql,
                        range,
                        &lexed,
                        false,
                        &mut verdicts,
                    )
                {
                    continue;
                }
            }
            result.ranges.push(range);
            result.errors.extend(
                coarse_errors
                    .iter()
                    .filter(|(span, _)| range.contains_range(*span))
                    .map(|(span, msg)| SplitDiagnostic::new(msg.clone(), *span)),
            );
            continue;
        }

        // Recovery pass: re-split this fragment on its own, this time treating
        // blank lines as statement boundaries. Its lexing errors are ignored;
        // the whole-source lex above already reported them.
        let offset = range.start();
        let fragment = Lexer::without_copy_data(&sql[range]).lex();
        let mut verdicts = ParseVerdicts::new(range, &fragment);
        let mut recovered = split_pass(
            &fragment,
            true,
            HoldBack::All,
            Some((&mut verdicts, offset)),
        );

        let whole_parses = verdicts.parses(range, &sql[range]);
        if whole_parses
            && (continues_schema_elements(&fragment, &recovered.ranges)
                || !splits_into_valid_statements(
                    &sql[range],
                    &recovered.ranges,
                    &mut verdicts,
                    offset,
                ))
        {
            // PostgreSQL is happy with the fragment as a whole, so any splitter
            // complaint about it was a false positive. Drop it with the blank line.
            result.ranges.push(range);
            continue;
        }

        // Cut at the statement keywords it holds back, the fragment may be statements that each
        // parse, with the blank line in one of them, e.g. `SELECT` and `DELETE FROM t`, a blank
        // line and `RETURNING x`. Then Postgres reads it so, whatever the pieces between the
        // blank lines are. Cost: a split at the keywords as below, and a parse of each statement.
        let (ranges_len, errors_len) = (result.ranges.len(), result.errors.len());
        if !whole_parses
            && holds_back
            && result.push_split_at_operand_keywords(sql, range, &fragment, false, &mut verdicts)
        {
            if result
                .ranges
                .get(ranges_len..)
                .unwrap_or_default()
                .iter()
                .all(|statement| verdicts.parses(*statement, &sql[*statement]))
            {
                continue;
            }
            result.ranges.truncate(ranges_len);
            result.errors.truncate(errors_len);
        }

        // A piece after a blank line in a statement is read as the rest of it, and a piece that
        // holds back a statement start may be split again at it, replacing the errors of the
        // recovery pass in it.
        let mut split_again = Vec::new();
        let mut open = None;
        for piece in std::mem::take(&mut recovered.ranges) {
            if result.push_continuation(sql, piece + offset, ranges_len, &mut open, &mut verdicts) {
                split_again.push(piece);
            } else if result.push_piece(
                sql,
                piece + offset,
                recovered.holds_back(piece),
                &mut verdicts,
            ) {
                open = None;
                split_again.push(piece);
            }
        }
        result.errors.extend(
            recovered
                .errors
                .into_iter()
                .map(|err| (fragment.range(err.token), err.msg))
                .filter(|(span, _)| !split_again.iter().any(|piece| piece.contains_range(*span)))
                .map(|(span, msg)| SplitDiagnostic::new(msg, span + offset)),
        );
    }

    // Both are ordered, so one pass finds the statements that don't start a range of the first
    // pass.
    let mut coarse_starts = coarse_starts.into_iter().peekable();
    result.recovered_starts = result
        .ranges
        .iter()
        .map(|range| range.start())
        .filter(|&start| {
            while coarse_starts.next_if(|&coarse| coarse < start).is_some() {}
            coarse_starts.peek() != Some(&start)
        })
        .collect();
    result.count_parentheses(&lexed);
    result
}

impl SplitResult {
    /// The ranges of the COPY data blocks, in file order, each up to and including its `\.`.
    pub fn copy_data(&self) -> &[TextRange] {
        &self.copy_data
    }

    /// Whether the statement that starts at `start` was cut out of a longer range of the first
    /// pass, see [`SplitResult::recovered_starts`].
    fn is_recovered(&self, start: TextSize) -> bool {
        self.recovered_starts.binary_search(&start).is_ok()
    }

    /// The first statement of `old`, split into `self`, that a change at `change_start` touches:
    /// the first one that doesn't end before it. A statement that ends right where the change
    /// starts, or only whitespace and comments before it, counts as touched, because typing at
    /// its end can extend it: typing after `select ` extends `select`, and so does typing after
    /// `select /* c */`. Cost: a scan of the whitespace before the change, a binary search, and
    /// a lex of the text between the statement before and the change, which is in the region.
    fn touched(&self, old: &str, change_start: usize) -> Option<usize> {
        let touched_from = TextSize::try_from(
            old.get(..change_start)?
                .trim_end_matches(|c: char| c.is_ascii_whitespace())
                .len(),
        )
        .ok()?;
        let touched = self
            .ranges
            .partition_point(|range| range.end() < touched_from);
        let Some(before) = touched.checked_sub(1) else {
            return Some(touched);
        };
        let gap = old.get(usize::from(self.ranges.get(before)?.end())..change_start)?;
        let only_comments = Lexer::without_copy_data(gap).lex().tokens().all(|kind| {
            TRIVIA_TOKENS.contains(&kind)
                || matches!(kind, SyntaxKind::LINE_ENDING | SyntaxKind::EOF)
        });
        Some(if only_comments { before } else { touched })
    }

    /// Sets [`SplitResult::paren_signatures`] and [`SplitResult::after_meta_command`] from the
    /// tokens of `lexed`, the text of the statements. Every parenthesis is in a statement, so the
    /// signatures of the statements fold into that of the text, and psql input is in none. COPY
    /// data leaves the parentheses as they are, see [`SplitResult::lexer_parens`]. Cost: one walk
    /// over the tokens.
    fn count_parentheses(&mut self, lexed: &Lexed) {
        self.paren_signatures = vec![ParenSignature::default(); self.ranges.len()];
        self.after_meta_command = vec![false; self.ranges.len()];
        let mut at = 0;
        for idx in 0..lexed.len() {
            // `None` for a meta-command.
            let paren = match lexed.kind(idx) {
                SyntaxKind::L_PAREN => Some(ParenSignature { close: 0, open: 1 }),
                SyntaxKind::R_PAREN => Some(ParenSignature { close: 1, open: 0 }),
                SyntaxKind::META_COMMAND => None,
                _ => continue,
            };
            let start = lexed.range(idx).start();
            while self
                .ranges
                .get(at)
                .is_some_and(|range| range.end() <= start)
            {
                at += 1;
            }
            let Some(paren) = paren else {
                debug_assert!(
                    self.ranges
                        .get(at)
                        .is_none_or(|range| range.start() > start),
                    "a meta-command in a statement at {start:?}"
                );
                if let Some(after_meta_command) = self.after_meta_command.get_mut(at) {
                    *after_meta_command = true;
                }
                continue;
            };
            debug_assert!(
                self.ranges
                    .get(at)
                    .is_some_and(|range| range.contains(start)),
                "a parenthesis outside the statements at {start:?}"
            );
            if let Some(signature) = self.paren_signatures.get_mut(at) {
                *signature = signature.then(paren);
            }
        }
    }

    /// The parentheses that the lexer counts from the end of the statement before
    /// `statements.start` to the end of `statements.end - 1`. Like psql, it reads COPY data only
    /// after a COPY outside parentheses, and counts them to the end of the text, but a
    /// meta-command closes all of them. COPY data closes none: it follows the line of the COPY,
    /// and in `copy t from stdin;(`, the `(` after the COPY stays open after it. So `open` of
    /// those from the first statement is how many are open at the end of the last one. `None` if
    /// `statements` is out of bounds.
    fn lexer_parens(&self, statements: std::ops::Range<usize>) -> Option<ParenSignature> {
        let signatures = self.paren_signatures.get(statements.clone())?;
        let after_meta_command = self.after_meta_command.get(statements)?;
        Some(signatures.iter().zip(after_meta_command).fold(
            ParenSignature::default(),
            |folded, (&signature, &after_meta_command)| {
                let folded = if after_meta_command {
                    folded.then(ParenSignature::META_COMMAND)
                } else {
                    folded
                };
                folded.then(signature)
            },
        ))
    }

    /// The last statement at or before `first`, and at most [`LEXER_FRESH_STATEMENTS_MAX`]
    /// before it, at which the lexer's COPY tracking is that of a fresh lexer, and which isn't
    /// cut out of a longer range of the first pass, see [`SplitResult::recovered_starts`]. From
    /// there, the text lexes alone as in the whole text, see
    /// [`LexerState`](pgls_lexer::LexerState). The lexer is fresh at the start of the text, and
    /// on a new line after a statement that ends with a `;` outside parentheses and outside a
    /// `BEGIN … END` block, see [`SplitResult::block_semicolons`]: the `;` ends the statement for
    /// the lexer, a meta-command after it too, and a line break reads the COPY data of a `COPY
    /// ... FROM STDIN` before it. Not after COPY data alone: in `copy t from
    /// stdin; select 1`, the statement `select 1` goes on after the data. Nor after a line break
    /// in a block comment: in `copy t from stdin; /* a` and `b */ select 1` on the next line,
    /// the data starts after `select 1`. `None` if `first` is out of bounds, `Some(None)` if
    /// there is no such statement. Cost: a fold of the signatures of the statements before it,
    /// and a lex of the text between the statements it checks.
    fn fresh_lexer_start(&self, old: &str, first: usize) -> Option<Option<usize>> {
        let low = first.saturating_sub(LEXER_FRESH_STATEMENTS_MAX);
        let before_low = self.lexer_parens(0..low)?;
        for index in (low..=first).rev() {
            let Some(previous) = index.checked_sub(1) else {
                return Some(Some(index));
            };
            let (before, statement) = (self.ranges.get(previous)?, self.ranges.get(index)?);
            if !self.is_recovered(statement.start())
                && old
                    .get(usize::from(before.start())..usize::from(before.end()))?
                    .ends_with(';')
                && self
                    .block_semicolons
                    .binary_search(&before.end().checked_sub(TextSize::from(1))?)
                    .is_err()
                && before_low.then(self.lexer_parens(low..index)?).open == 0
                // A line break token, not one in a block comment.
                && {
                    let between = Lexer::without_copy_data(
                        old.get(usize::from(before.end())..usize::from(statement.start()))?,
                    )
                    .lex();
                    (0..between.len()).any(|idx| {
                        between.kind(idx) == SyntaxKind::LINE_ENDING
                            && between.text(idx).contains('\n')
                    })
                }
            {
                return Some(Some(index));
            }
        }
        Some(None)
    }

    /// Pushes `piece` of `sql`, a statement of a pass, split again at the statement keywords it
    /// holds back if `holds_back` and it doesn't parse, see
    /// [`SplitResult::push_split_at_operand_keywords`], and returns whether it was. Then its
    /// statements and errors replace the pass's.
    ///
    /// A blank line in the piece is one the recovery pass doesn't cut at, like one in a `(` that's
    /// never closed. Once the piece is cut at a keyword before it, the split can cut at it too,
    /// and the statement after it has no context of the one before, like the column `insert` of
    /// the SELECT INTO `select t %`, a blank line and `s % insert into t`, which a split on its
    /// own reads as an operand of `s %`. So where the split cuts at a blank line, the piece is
    /// split again with blank lines as whitespace, and each statement over a blank line that
    /// doesn't parse is split again with them as boundaries, as
    /// [`SplitResult::push_continuation`] keeps a statement over a blank line only if it parses.
    ///
    /// Cost: a lex of the piece and a split at the keywords, see
    /// [`SplitResult::push_split_at_operand_keywords`]. Where that cuts at a blank line, another
    /// split of the piece, a parse of each statement over a blank line, through `verdicts`, and a
    /// lex and a split of each one that doesn't parse, each split within the limits of
    /// [`SplitResult::push_split_at_operand_keywords`]. Those statements are disjoint parts of the
    /// piece.
    fn push_piece(
        &mut self,
        sql: &str,
        piece: TextRange,
        holds_back: bool,
        verdicts: &mut ParseVerdicts,
    ) -> bool {
        if !holds_back || verdicts.parses(piece, &sql[piece]) {
            self.ranges.push(piece);
            return false;
        }
        let lexed = Lexer::without_copy_data(&sql[piece]).lex();
        let (ranges_len, errors_len) = (self.ranges.len(), self.errors.len());
        if !self.push_split_at_operand_keywords(sql, piece, &lexed, true, verdicts) {
            self.ranges.push(piece);
            return false;
        }
        if !lexed.has_blank_line() {
            return true;
        }
        let blank_lines: Vec<TextRange> = (0..lexed.len())
            .filter(|&idx| {
                lexed.kind(idx) == SyntaxKind::LINE_ENDING && lexed.line_ending_count(idx) >= 2
            })
            .map(|idx| lexed.range(idx) + piece.start())
            .collect();
        // The first blank line at or after `at`.
        let blank_line_from = |at: TextSize| {
            blank_lines
                .get(blank_lines.partition_point(|blank_line| blank_line.start() < at))
                .copied()
        };
        let cuts_at_blank_line = self
            .ranges
            .get(ranges_len..)
            .unwrap_or_default()
            .windows(2)
            .any(|pair| match pair {
                [before, after] => blank_line_from(before.end())
                    .is_some_and(|blank_line| blank_line.end() <= after.start()),
                _ => false,
            });
        if !cuts_at_blank_line {
            return true;
        }
        let cut = self.ranges.split_off(ranges_len);
        let cut_errors = self.errors.split_off(errors_len);
        if !self.push_split_at_operand_keywords(sql, piece, &lexed, false, verdicts) {
            self.ranges.extend(cut);
            self.errors.extend(cut_errors);
            return true;
        }
        let statements = self.ranges.split_off(ranges_len);
        let errors = self.errors.split_off(errors_len);
        let mut split_again = Vec::new();
        for statement in statements {
            if blank_line_from(statement.start())
                .is_some_and(|blank_line| statement.contains_range(blank_line))
                && !verdicts.parses(statement, &sql[statement])
                && self.push_split_at_operand_keywords(
                    sql,
                    statement,
                    &Lexer::without_copy_data(&sql[statement]).lex(),
                    true,
                    verdicts,
                )
            {
                split_again.push(statement);
            } else {
                self.ranges.push(statement);
            }
        }
        self.errors.extend(errors.into_iter().filter(|err| {
            err.span().is_none_or(|span| {
                !split_again
                    .iter()
                    .any(|statement| statement.contains_range(span))
            })
        }));
        true
    }

    /// Pushes the statements of `piece` of `sql`, a piece of the recovery pass after a blank line
    /// in a statement, read as the rest of that statement, and returns whether it did. The
    /// statement starts at the start of the last of the statements from `first` on, those of the
    /// range so far, unless that one ends with a `;`. The recovery pass splits the piece on its
    /// own, so it reads a name or a type at its start as what starts a statement, like the label
    /// `case` in `select 1 as`, a blank line and `case select 1` as a `CASE` that holds the
    /// `SELECT`, or the type `insert` of `select`, a blank line and `1::insert into a select 1`
    /// as an operand, and misses the cut that Postgres' grammar forces before `select 1`. The
    /// statement before the blank line is only known once the piece before it is split again,
    /// see [`SplitResult::push_piece`], since it can start at a statement keyword held back in
    /// the recovery pass, like the `select` after `%select` and a line break.
    ///
    /// The statement and the piece are split as one text, with the blank line as whitespace, and
    /// the statement over the blank line is cut at it. The piece is read so only if that
    /// statement parses; otherwise the blank line is where the text resynchronises, e.g. after a
    /// `BEGIN ATOMIC` without its `END`. Each statement after it is pushed like a piece, see
    /// [`SplitResult::push_piece`], with its errors of the split.
    ///
    /// A piece that ends inside the statement leaves it open, whether it finishes it or not, like
    /// `%` after `select ''` and a blank line, or `1` after `select`: `open` is then set to its
    /// start, and the piece after the next blank line is read as the rest of it, from there, as
    /// in `select '' % insert g`, or `select 1 case`. The caller sets `open` to `None` where it
    /// splits the piece again. A statement over blank lines longer than [`CONTINUATION_LEN_MAX`]
    /// isn't left open.
    ///
    /// Cost: a lex and a split pass of the statement and the piece, and a parse of the statement
    /// over the blank line, through `verdicts`. The statement before is the last of the piece
    /// before, or the one left open, of at most [`CONTINUATION_LEN_MAX`] bytes, so each piece is
    /// split at most twice, and lexed at most once more within that many bytes before it.
    fn push_continuation(
        &mut self,
        sql: &str,
        piece: TextRange,
        first: usize,
        open: &mut Option<TextSize>,
        verdicts: &mut ParseVerdicts,
    ) -> bool {
        let open_start = open.take();
        let Some(&before) = self.ranges.get(first..).and_then(<[TextRange]>::last) else {
            return false;
        };
        debug_assert!(
            before.end() <= piece.start(),
            "{before:?} overlaps {piece:?}"
        );
        debug_assert!(
            open_start.is_none_or(|start| start <= before.start()),
            "the statement left open at {open_start:?} starts after {before:?}"
        );
        if sql[before].ends_with(';') {
            return false;
        }
        let text = TextRange::new(open_start.unwrap_or(before.start()), piece.end());
        let lexed = Lexer::without_copy_data(&sql[text]).lex();
        let gap = TextRange::new(before.end(), piece.start()) - text.start();
        if !(0..lexed.len()).any(|idx| {
            lexed.kind(idx) == SyntaxKind::LINE_ENDING
                && lexed.line_ending_count(idx) >= 2
                && gap.contains_range(lexed.range(idx))
        }) {
            return false;
        }
        let pass = split_pass(
            &lexed,
            false,
            HoldBack::All,
            Some((&mut *verdicts, text.start())),
        );
        let piece_start = piece.start() - text.start();
        let Some(over) = pass
            .ranges
            .iter()
            .position(|statement| statement.end() > piece_start)
        else {
            return false;
        };
        let Some(&statement) = pass.ranges.get(over) else {
            return false;
        };
        if statement.start() >= piece_start {
            return false;
        }
        if over + 1 == pass.ranges.len() {
            if usize::from(statement.len()) <= CONTINUATION_LEN_MAX {
                *open = Some(statement.start() + text.start());
            } else {
                tracing::debug!(
                    "push_continuation: not leaving a statement of more than \
                     {CONTINUATION_LEN_MAX} bytes open over a blank line"
                );
            }
        }
        if !verdicts.parses(statement + text.start(), &sql[statement + text.start()]) {
            return false;
        }
        self.ranges.push(TextRange::new(
            piece.start(),
            statement.end() + text.start(),
        ));
        let mut split_again = Vec::new();
        for &statement in pass.ranges.get(over + 1..).unwrap_or_default() {
            if self.push_piece(
                sql,
                statement + text.start(),
                pass.holds_back(statement),
                verdicts,
            ) {
                split_again.push(statement);
            }
        }
        self.errors.extend(
            pass.errors
                .into_iter()
                .map(|err| (lexed.range(err.token), err.msg))
                .filter(|(span, _)| {
                    span.start() >= piece_start
                        && !split_again
                            .iter()
                            .any(|statement| statement.contains_range(*span))
                })
                .map(|(span, msg)| SplitDiagnostic::new(msg, span + text.start())),
        );
        true
    }

    /// Splits `range` of `sql` at the statement keywords it holds back, e.g. the `update` after
    /// `where`, if PostgreSQL can't parse the range as a whole but a statement that starts at
    /// one of them: that is what a `;` missing before it looks like, as when a statement is
    /// typed above another one. A keyword after a statement that doesn't parse, like the
    /// `insert` after `randomness`, starts a statement if the range doesn't parse, whether the
    /// statement after it does or not. Pushes the statements and their errors, and returns
    /// whether it did. A range that stays whole is one statement, finished or not, like `where
    /// update = ` while typing. The caller has found out that the range doesn't parse.
    ///
    /// The keywords after a token that needs an operand are tried as operands first: if each
    /// statement that holds one back parses once the range is cut at the other keywords, they
    /// are, e.g. the `insert` of `select e%insert into t` in `c select e%insert into t select`.
    /// Otherwise the range is cut at them too, but only between the statement starts that both
    /// ways share, where such a statement is: in `- insert into t select SELECT-insert into t
    /// select`, the first `insert` starts a statement, and the second is a column of a `SELECT
    /// INTO`. Where a keyword after an operand starts a statement, the rest of the range is split
    /// again from it, since a later one can be an operand of a statement after it: in `.with x
    /// as (select 1) cycle (1; select s%insert into t select`, the `with` starts a statement, and
    /// the `insert` is a column.
    ///
    /// `lexed` is the tokens of the range, lexed without COPY data. The rest of the range from a
    /// split on is its tokens from there on, see [`Lexed::suffix`], so the range is lexed once.
    ///
    /// Cost: per split of the rest, at most [`OPERAND_KEYWORD_SPLITS_MAX`], a copy of its tokens,
    /// two split passes over it and a parse of each statement in it with a keyword after an
    /// operand. Each piece of the range is parsed once, see [`ParseVerdicts`]: the statements of
    /// the rest are the same at each split up to the next keyword after an operand, and the two
    /// passes ask about the same statements up to the first keyword they treat differently. Those
    /// parses are at most [`OPERAND_KEYWORD_PARSES_MAX`] per range, each of at most
    /// [`OPERAND_KEYWORD_STATEMENT_LEN_MAX`] bytes, see [`OperandKeywordParses`]: 256 KiB per
    /// range, whatever its length. A 20k-statement file with 100 garbage statements of 3 KB splits
    /// in about 0.14 s in a release build, a 200 KB range of such garbage in about 20 ms.
    fn push_split_at_operand_keywords(
        &mut self,
        sql: &str,
        range: TextRange,
        lexed: &Lexed,
        blank_line_is_boundary: bool,
        verdicts: &mut ParseVerdicts,
    ) -> bool {
        let mut ranges = Vec::new();
        let mut errors: Vec<(TextRange, String)> = Vec::new();
        let mut starts_statement = false;
        let mut from = range.start();
        let mut parses = OperandKeywordParses::default();
        for splits in 1..=OPERAND_KEYWORD_SPLITS_MAX {
            let rest = TextRange::new(from, range.end());
            let offset = rest.start();
            let suffix;
            let fragment = if from == range.start() {
                lexed
            } else {
                let sliced = lexed.suffix(from - range.start());
                debug_assert!(sliced.is_some(), "no token of the range starts at {from:?}");
                suffix = sliced.unwrap_or_else(|| Lexer::without_copy_data(&sql[rest]).lex());
                debug_assert!(
                    suffix.same_tokens(&Lexer::without_copy_data(&sql[rest]).lex()),
                    "the tokens of the range from {from:?} on differ from a lex of the rest"
                );
                &suffix
            };
            let held = split_pass(
                fragment,
                blank_line_is_boundary,
                HoldBack::Operands,
                Some((&mut *verdicts, offset)),
            );
            let held_parses: Vec<bool> = held
                .ranges
                .iter()
                .map(|piece| {
                    !held.operand_keywords.any_in(*piece)
                        || parses.parses(verdicts, *piece + offset, &sql[*piece + offset])
                            == Some(true)
                })
                .collect();
            if from == range.start()
                && held.ranges.len() > 1
                && held_parses.iter().all(|&parses| parses)
            {
                self.ranges
                    .extend(held.ranges.into_iter().map(|r| r + offset));
                self.errors.extend(
                    held.errors.into_iter().map(|err| {
                        SplitDiagnostic::new(err.msg, fragment.range(err.token) + offset)
                    }),
                );
                return true;
            }
            let cut = split_pass(
                fragment,
                blank_line_is_boundary,
                HoldBack::Nothing,
                Some((&mut *verdicts, offset)),
            );
            // Both passes start a statement at the first token, and from a statement start they
            // share they go on alike up to the next keyword after an operand. Between two such
            // starts, the statements of the first pass are taken if each that holds back a
            // keyword parses. Every step of the inner loop moves one of `held_end` and `cut_end`
            // by one.
            let mut cut_stretches: Vec<TextRange> = Vec::new();
            // The start of the statement at a keyword after an operand to split the rest from.
            let mut split_again = None;
            // More than one statement means a cut at a keyword after a statement that doesn't
            // parse.
            starts_statement = starts_statement || held.ranges.len() > 1;
            let (mut held_start, mut cut_start) = (0, 0);
            while held_start < held.ranges.len() && cut_start < cut.ranges.len() {
                let (mut held_end, mut cut_end) = (held_start + 1, cut_start + 1);
                loop {
                    match (held.ranges.get(held_end), cut.ranges.get(cut_end)) {
                        (Some(next_held), Some(next_cut))
                            if next_held.start() == next_cut.start() =>
                        {
                            break;
                        }
                        (Some(next_held), Some(next_cut))
                            if next_held.start() < next_cut.start() =>
                        {
                            held_end += 1
                        }
                        (Some(_), Some(_)) => cut_end += 1,
                        _ => {
                            (held_end, cut_end) = (held.ranges.len(), cut.ranges.len());
                            break;
                        }
                    }
                }
                if held_parses
                    .get(held_start..held_end)
                    .is_some_and(|stretch| stretch.iter().all(|&parses| parses))
                {
                    // The statement at the keyword after an operand that the rest is split from
                    // parses with the keywords after an operand in it held back, like `INSERT INTO
                    // update VALUES (1)` after `DELETE FROM a *`, though cut at them it doesn't:
                    // the keyword starts it.
                    starts_statement = starts_statement
                        || (held_start == 0
                            && from != range.start()
                            && held
                                .ranges
                                .first()
                                .is_some_and(|first| held.operand_keywords.any_in(*first)));
                    let held_stretch = held.ranges.get(held_start..held_end).unwrap_or_default();
                    ranges.extend(held_stretch.iter().map(|&r| r + offset));
                } else {
                    let mut cut_stretch = cut.ranges.get(cut_start..cut_end).unwrap_or_default();
                    // Each statement keyword the pass didn't hold back starts a statement.
                    starts_statement = starts_statement
                        || cut_stretch.iter().any(|piece| {
                            cut.unfinished_keywords.start(*piece)
                                || (cut.operand_keywords.start(*piece)
                                    && parses.parses(
                                        verdicts,
                                        *piece + offset,
                                        &sql[*piece + offset],
                                    ) != Some(false))
                        });
                    let mut end = cut
                        .ranges
                        .get(cut_end)
                        .map_or(TextSize::of(&sql[rest]), |next| next.start());
                    if let Some(at) = cut_stretch
                        .iter()
                        .skip(1)
                        .position(|piece| cut.operand_keywords.start(*piece))
                    {
                        if splits < OPERAND_KEYWORD_SPLITS_MAX && !parses.beyond_limits {
                            cut_stretch = cut_stretch.get(..=at).unwrap_or_default();
                            split_again = cut.ranges.get(cut_start + at + 1);
                            end = split_again.map_or(end, |next| next.start());
                        } else if !parses.beyond_limits {
                            tracing::debug!(
                                "push_split_at_operand_keywords: cutting the rest at every \
                                 keyword after an operand after {OPERAND_KEYWORD_SPLITS_MAX} \
                                 splits"
                            );
                        }
                    }
                    ranges.extend(cut_stretch.iter().map(|&r| r + offset));
                    if let Some(first) = cut_stretch.first() {
                        cut_stretches.push(TextRange::new(first.start(), end));
                    }
                    if split_again.is_some() {
                        break;
                    }
                }
                (held_start, cut_start) = (held_end, cut_end);
            }
            // The errors of the statements before the start the rest is split from.
            let taken_end = split_again.map_or(TextSize::of(&sql[rest]), |next| next.start());
            let in_cut_stretch =
                |span: &TextRange| cut_stretches.iter().any(|s| s.contains_range(*span));
            errors.extend(
                held.errors
                    .into_iter()
                    .map(|err| (fragment.range(err.token), err.msg))
                    .filter(|(span, _)| span.end() <= taken_end && !in_cut_stretch(span))
                    .chain(
                        cut.errors
                            .into_iter()
                            .map(|err| (fragment.range(err.token), err.msg))
                            .filter(|(span, _)| in_cut_stretch(span)),
                    )
                    .map(|(span, msg)| (span + offset, msg)),
            );
            match split_again {
                Some(next) => from = next.start() + offset,
                None => break,
            }
        }
        if !starts_statement {
            return false;
        }
        errors.sort_by_key(|(span, _)| span.start());
        self.ranges.extend(ranges);
        self.errors.extend(
            errors
                .into_iter()
                .map(|(span, msg)| SplitDiagnostic::new(msg, span)),
        );
        true
    }
}

/// The longest statement over blank lines, in bytes, that [`SplitResult::push_continuation`]
/// leaves open for the piece after the next blank line, like `UNFINISHED_STATEMENT_LEN_MAX`.
/// Beyond it, that piece is read as the rest of the last statement before the blank line only, so
/// a range of garbage with a blank line on every line is lexed and split in linear time.
const CONTINUATION_LEN_MAX: usize = 8 * 1024;

/// How often [`SplitResult::push_split_at_operand_keywords`] splits a range: once, and again from
/// each keyword after an operand that starts a statement. Past it, the rest of the range is cut at
/// every such keyword.
const OPERAND_KEYWORD_SPLITS_MAX: usize = 16;

/// The most statements with a keyword after an operand that
/// [`SplitResult::push_split_at_operand_keywords`] parses in one range. Postgres' regression SQL
/// needs one; the fuzz corpus of `splitter_vs_parser`, garbage of at most 3,000 bytes, up to 65.
/// Past it, the rest of the range is cut at every keyword after an operand, as past
/// [`OPERAND_KEYWORD_SPLITS_MAX`].
const OPERAND_KEYWORD_PARSES_MAX: usize = 32;

/// The longest statement with a keyword after an operand that
/// [`SplitResult::push_split_at_operand_keywords`] parses, in bytes, like
/// `UNFINISHED_STATEMENT_LEN_MAX`. Beyond it, the rest of the range is cut at every keyword after
/// an operand, as past [`OPERAND_KEYWORD_SPLITS_MAX`].
const OPERAND_KEYWORD_STATEMENT_LEN_MAX: usize = 8 * 1024;

/// The statements around a change that are split again by [`split_edited`], on each side of it.
/// The ones farthest from the change have to come out as before, which shows that the split
/// around the change doesn't depend on the text outside of it.
const EDIT_CONTEXT_STATEMENTS: usize = 2;

/// How many times [`split_edited`] adds a statement after the change to the region when the
/// statements after it don't line up with those of `old`, before it splits all of the text. A
/// statement typed above another one changes whether the first pass cuts that one out of a longer
/// range at almost every keystroke, and the statement after it lines up.
const EDIT_CONTEXT_GROWTHS_MAX: usize = 2;

/// How many statements before the region [`split_edited`] looks for one at which the lexer is
/// fresh, see [`SplitResult::fresh_lexer_start`], in a text that can hold COPY data, before it
/// splits all of the text. Statements that end with `;` on their own line are such statements,
/// so the first one usually is. There's none after a `(` that's never closed.
const LEXER_FRESH_STATEMENTS_MAX: usize = 8;

/// Bytes that can open or close a string, a quoted identifier, a comment or a psql command. A
/// change that touches one can change how the text after it is lexed, so [`split_edited`] widens
/// it to the tokens it changes, see [`TextChange::resync`].
const LEXER_STATE_BYTES: &[u8] = b"$'\"/*-\\";

/// Splits `new` like [`split`], reusing `previous`, the split of `old`.
///
/// Only the statements around the part of the text that changed are split again: from
/// [`EDIT_CONTEXT_STATEMENTS`] statements before it to as many after it, or a few more. The rest
/// is taken from `previous`, shifted by the change in length. The result is the same as
/// `split(new)`. It falls back to splitting all of `new` when the change can affect statements
/// far from it: when it opens or closes a quote or a comment whose tokens don't line up with the
/// old ones again soon after it, when the region holds COPY data, or when the statements at the
/// edges of the region don't come out as before.
pub fn split_edited(old: &str, previous: &SplitResult, new: &str) -> SplitResult {
    split_region(old, previous, new).unwrap_or_else(|| split(new))
}

/// The work of [`split_edited`]. `None` means that the region can't be split on its own, and the
/// caller splits all of `new`.
///
/// It works in four steps:
/// 1. Find the change: the text between the common prefix and the common suffix of `old` and
///    `new`. Give up if it touches the end of COPY data. If it touches a quote, a comment or a
///    psql command, widen it to the tokens it changes, and give up if they don't line up with
///    the old ones within [`RESYNC_BYTES_MAX`](change::RESYNC_BYTES_MAX) after it.
/// 2. Pick the region: the statements of `previous` that the change touches, plus
///    [`EDIT_CONTEXT_STATEMENTS`] on each side and the rest of the ranges of the first pass they
///    were cut out of, and split that part of `new` alone.
/// 3. Check that the context statements before the change come out of the region as before, and
///    the statements at the end of the region as before from one that starts a range of the
///    first pass after the change. If they don't, the change reaches beyond the region, the
///    region's start isn't a statement start, or the first pass looks past the region's end.
///    If the statements after the change don't line up, try again with one more of them, at
///    most [`EDIT_CONTEXT_GROWTHS_MAX`] times.
/// 4. Put the result together: `previous` before the region, the region, and `previous` after
///    the region, shifted by the change in length. The errors are combined the same way.
fn split_region(old: &str, previous: &SplitResult, new: &str) -> Option<SplitResult> {
    // Step 1: the change is `prefix..old_end` in `old` and `prefix..new_end` in `new`.
    let change = TextChange::between(old, new);
    if change.is_empty() {
        return Some(previous.clone());
    }
    let TextChange {
        start: prefix,
        old_end,
        new_end,
    } = change;
    let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());

    // A line that is exactly `\.` ends the COPY data of a COPY statement anywhere before it, so
    // a change that makes one or unmakes one can start or end COPY data far from it: `\.x` →
    // `\.`, `\.select 1;` → `\.\nselect 1;`, or `x\.` → `\.`. So the lines of the change, from
    // the start of the line it starts on to the end of the line it ends on, have to have the
    // same such lines in `old` and `new`, at the same distance from their end. The text before
    // and after the change is the same in both. Cost: a scan of the lines of the change.
    let line_start = old
        .get(..prefix)?
        .rfind('\n')
        .map_or(0, |line_break| line_break + 1);
    let copy_ends = |text: &str, end: usize| -> Vec<usize> {
        let line_end = text
            .get(end..)
            .and_then(|after| after.find('\n'))
            .map_or(text.len(), |line_break| end + line_break + 1);
        let lines = text.get(line_start..line_end).unwrap_or_default();
        lines
            .split_inclusive('\n')
            .scan(lines.len(), |to_end, line| {
                let line_to_end = *to_end;
                *to_end -= line.len();
                Some((line_to_end, Lexer::ends_copy_data(line)))
            })
            .filter_map(|(to_end, ends)| ends.then_some(to_end))
            .collect()
    };
    if copy_ends(old, old_end) != copy_ends(new, new_end) {
        return None;
    }
    // The change, with a byte of context on each side, because two bytes can form a token like
    // `/*` or `--` together. If it touches a byte that can open or close a quote, a comment or a
    // psql command, the tokens after it can change too, so the change is widened to the tokens
    // it changes, see [`TextChange::resync`]. It's lexed from the start of the statement where
    // the region starts, which is a token start before the change in both texts.
    let touches_lexer_state = |text: &[u8], end: usize| {
        text.get(prefix.saturating_sub(1)..(end + 1).min(text.len()))
            .is_none_or(|change| change.iter().any(|byte| LEXER_STATE_BYTES.contains(byte)))
    };
    let change =
        if touches_lexer_state(old_bytes, old_end) || touches_lexer_state(new_bytes, new_end) {
            let first = previous
                .touched(old, prefix)?
                .saturating_sub(EDIT_CONTEXT_STATEMENTS);
            let from = if first == 0 {
                0
            } else {
                usize::from(previous.ranges.get(first)?.start())
            };
            change.resync(old, new, from)?
        } else {
            change
        };

    for growths in 0..=EDIT_CONTEXT_GROWTHS_MAX {
        if let Some(result) = split_around(
            old,
            previous,
            new,
            change,
            EDIT_CONTEXT_STATEMENTS + growths,
        )? {
            return Some(result);
        }
    }
    tracing::debug!(
        "split_edited: splitting all of the text, the statements after the change don't line up \
         after {EDIT_CONTEXT_GROWTHS_MAX} more"
    );
    None
}

/// Steps 2 to 4 of [`split_region`], with `after_context` statements after the change. `None`
/// means that the region can't be split on its own, and `Some(None)` that the statements after
/// the change don't line up with those of `old`, which they may with more of them.
fn split_around(
    old: &str,
    previous: &SplitResult,
    new: &str,
    change: TextChange,
    after_context: usize,
) -> Option<Option<SplitResult>> {
    let TextChange {
        start: prefix,
        old_end,
        new_end,
    } = change;

    // Step 2: pick the region. All indices are into the statements of `previous`, so into `old`.
    let ranges = &previous.ranges;
    let to_size = |offset: usize| TextSize::try_from(offset).ok();
    let old_end_size = to_size(old_end)?;
    // The statements from `touched` to `after` (exclusive) are the ones that the change touches,
    // see [`SplitResult::touched`]: `after` is the first one that starts at or after its end.
    // The statements from `first` to `last` (exclusive) are split again: the touched ones,
    // `EDIT_CONTEXT_STATEMENTS` before them and `after_context` after them, fewer at the start or
    // the end of the file.
    let touched = previous.touched(old, prefix)?;
    let after = ranges.partition_point(|range| range.start() < old_end_size);
    let mut first = touched.saturating_sub(EDIT_CONTEXT_STATEMENTS);
    let mut last = (after + after_context).min(ranges.len());
    // The region starts and ends between ranges of the first pass in `old`: the recovery cuts a
    // range by all of its text, so the statements cut out of one, and their errors, depend on
    // the text on both sides of an edge of the region inside it. `select select- a comment with
    // x` is one range cut into three, and `with x` is an incomplete WITH only in it.
    let recovered = |index: usize| {
        ranges
            .get(index)
            .is_some_and(|range| previous.is_recovered(range.start()))
    };
    while first > 0 && recovered(first) {
        first -= 1;
    }
    // If a line of the text is `\.`, the text can hold COPY data, so the region also starts
    // where the lexer is fresh, see [`SplitResult::fresh_lexer_start`], and lexes alone as in
    // the whole text, COPY data included. If no line is `\.`, there's none in either text, and
    // the lexer's COPY tracking makes no difference.
    if previous.has_copy_end {
        let Some(fresh) = previous.fresh_lexer_start(old, first)? else {
            tracing::debug!(
                "split_edited: splitting all of the text, the lexer isn't fresh at any of the \
                 {LEXER_FRESH_STATEMENTS_MAX} statements before the region, and it holds a line \
                 that is `\\.`"
            );
            return None;
        };
        first = fresh;
    }
    while last < ranges.len() && recovered(last) {
        last += 1;
    }

    // The region in `new`: from the start of statement `first` to the end of statement
    // `last - 1`, moved by the change in length because it lies after the change. With no
    // statement left on a side, the region runs to that end of the file, so text before the
    // first or after the last statement, like a newly typed one, is split too.
    let start = if first == 0 {
        0
    } else {
        usize::from(ranges.get(first)?.start())
    };
    let new_region_end = if last == ranges.len() {
        new.len()
    } else {
        (usize::from(ranges.get(last.checked_sub(1)?)?.end()) + new.len()).checked_sub(old.len())?
    };
    // The region has to contain the whole change.
    if start > prefix || new_region_end < new_end {
        return None;
    }
    let old_region_end = (new_region_end + old.len()).checked_sub(new.len())?;
    let offset = to_size(start)?;
    // Moves a range of `old` that lies after the change to where it is in `new`.
    let shift = |range: TextRange| -> Option<TextRange> {
        let start = (usize::from(range.start()) + new.len()).checked_sub(old.len())?;
        let end = (usize::from(range.end()) + new.len()).checked_sub(old.len())?;
        Some(TextRange::new(to_size(start)?, to_size(end)?))
    };

    // `split` returns ranges relative to the region; `+ offset` makes them offsets into `new`.
    let region = split(&new[start..new_region_end]);
    // The same in `new`: if the recovery cut the last statement of the region out of a longer
    // range, the range can run on after the region, unless it starts after the change where a
    // range started in `old`, since the text from there on is the same. A larger region can end
    // after it.
    if last < ranges.len()
        && region
            .ranges
            .last()
            .is_some_and(|range| region.is_recovered(range.start()))
    {
        let last_range_start = region
            .ranges
            .iter()
            .rev()
            .find(|range| !region.is_recovered(range.start()))
            .map(|range| usize::from(range.start()) + start);
        let starts_range_in_old = |new_start: usize| {
            let old_start = (new_start + old.len())
                .checked_sub(new.len())
                .and_then(to_size);
            old_start.is_some_and(|old_start| {
                ranges
                    .binary_search_by_key(&old_start, |range| range.start())
                    .is_ok()
                    && !previous.is_recovered(old_start)
            })
        };
        if !last_range_start
            .is_some_and(|range_start| range_start >= new_end && starts_range_in_old(range_start))
        {
            return Some(None);
        }
    }
    let region_ranges: Vec<TextRange> = region.ranges.iter().map(|range| *range + offset).collect();

    // Whether a `(` is closed depends on all the text after it, see [`Splitter::parenthesis`].
    // The parentheses before the region have to be closed as before: those that the `)` of the
    // region and the `)` after it that the region's `(` don't take close, innermost first, so
    // their number. And as the region is split without the text after it, none of the region's
    // `(` may be closed after it. The parentheses after the region are closed as before, as the
    // text after them is the same. Cost: a fold of the signatures of all the statements.
    debug_assert_eq!(previous.paren_signatures.len(), ranges.len());
    let before_region = ParenSignature::fold(previous.paren_signatures.get(..first)?);
    let after_region = ParenSignature::fold(previous.paren_signatures.get(last..)?);
    let closed_before = |region: ParenSignature| {
        before_region
            .open
            .min(region.close + after_region.close.saturating_sub(region.open))
    };
    let new_signature = ParenSignature::fold(&region.paren_signatures);
    if closed_before(ParenSignature::fold(
        previous.paren_signatures.get(first..last)?,
    )) != closed_before(new_signature)
        || (new_signature.open > 0 && after_region.close > 0)
    {
        return None;
    }
    // If the text can hold COPY data, the region starts with a fresh lexer, so it lexes as in the
    // whole text, COPY data and all, up to where a `COPY ... FROM STDIN` in it looks for its data
    // past its end: if no line in the rest of the region is `\.`, one after the region may be.
    // Its `;` in a `BEGIN … END` block are those of the whole text too. After the region, the
    // text lexes as before if the lexer leaves the region in the same state as before, see
    // [`LexerState`](pgls_lexer::LexerState). If it doesn't, like after a `(` typed above a COPY,
    // the text after the region has to lex alike from both states until they're the same again,
    // as after a meta-command. There's no COPY data after the region if no line after it is
    // `\.`, and no `;` in a block if neither state is in one and no word after it can be
    // `BEGIN`. Cost: a lex of the region, two if it ends before the last statement, and if they
    // end in different states or miss the end of COPY data, two searches of the text after the
    // region and a lex of it from both states up to where they're the same again, at most
    // [`RESYNC_BYTES_MAX`](change::RESYNC_BYTES_MAX).
    let mut region_block_semicolons = Vec::new();
    if previous.has_copy_end {
        let new_lexed = Lexer::file(new.get(start..new_region_end)?).lex();
        region_block_semicolons = new_lexed.block_semicolons().map(|at| at + offset).collect();
        let new_state = new_lexed.end_state();
        if last < ranges.len() {
            let old_state = Lexer::file(old.get(start..old_region_end)?)
                .lex()
                .end_state();
            if new_state.copy_end_missing() || old_state != new_state {
                let after = old.get(old_region_end..)?;
                let copy_end_after = Lexer::has_copy_end(after);
                let block_after =
                    old_state.in_block() || new_state.in_block() || Lexer::may_open_block(after);
                if (copy_end_after && new_state.copy_end_missing())
                    || ((copy_end_after || block_after)
                        && old_state.lexes_alike(new_state, after, change::RESYNC_BYTES_MAX)
                            != Some(true))
                {
                    return None;
                }
            }
        }
    }

    // Step 3: the statements before and after the change come out as before, so the region
    // doesn't depend on the text around it. The context statements before the change must be
    // exactly the old ones, the statements at the end of the region the old ones shifted. If the
    // change reaches one of them, e.g. it merges a touched statement into it, the ranges differ
    // here and the whole file is split instead.
    let before = touched - first;
    if first > 0 && region_ranges.get(..before) != ranges.get(first..touched) {
        return None;
    }
    if last < ranges.len() {
        // They have to be cut out of a longer range of the first pass as before, too: the first
        // pass looks a few tokens past the end of the region, where `with` at the end of the
        // text starts a CTE but `with alter` doesn't, so it can cut a range at the last `with`
        // of the region that the whole text keeps whole. `lined_up` is the first statement of
        // `old` from which they all do. Cost: a comparison per statement of the region.
        let lined_up = last
            - region_ranges
                .iter()
                .zip(&region.ranges)
                .rev()
                .zip(ranges.get(..last)?.iter().rev())
                .take_while(|&((&new_range, region_range), &old_range)| {
                    shift(old_range) == Some(new_range)
                        && region.is_recovered(region_range.start())
                            == previous.is_recovered(old_range.start())
                })
                .count();
        // Either all the context statements after the change line up, or they do from a
        // statement `sync` after the change, with one after it, that starts a range of the first
        // pass in `old` and so in the region. The first pass starts afresh at a range's start, and
        // reads only a few tokens before it, which are the same in `old` and `new` after the
        // change. So the first passes of `old` and `new` agree from `sync` on, shifted, and the
        // region's agrees with them to its end. The statements between the change and `sync`
        // are the region's, like the touched ones.
        if lined_up > after && !(lined_up..last - 1).any(|sync| !recovered(sync)) {
            return Some(None);
        }
    }

    // Step 4: put the result together.
    //
    // The first and the last statement of the region only show that the region lines up with
    // the statements around it: the first one is split without the statements before it, and
    // the last one runs into the end of the region. Both are unchanged, so they are taken from
    // `previous`, like the statements outside the region.
    //
    // So the new statements are those of the region that start in `low..new_high`: after the
    // region's first statement and before its last one. `old_high` is where `new_high` was in
    // `old`. Statements `..kept_before` and `kept_after..` come from `previous`.
    let low = if first > 0 {
        ranges.get(first)?.end()
    } else {
        TextSize::from(0)
    };
    let (old_high, new_high) = if last < ranges.len() {
        let old_high = ranges.get(last.checked_sub(1)?)?.start();
        (old_high, shift(TextRange::empty(old_high))?.start())
    } else {
        (to_size(old.len())?, to_size(new.len())?)
    };
    let kept_before = if first > 0 { first + 1 } else { 0 };
    let kept_after = if last < ranges.len() {
        last - 1
    } else {
        ranges.len()
    };

    let in_region = |range: &TextRange| range.start() >= low && range.start() < new_high;
    let mut paren_signatures = Vec::with_capacity(ranges.len() + region_ranges.len());
    paren_signatures.extend_from_slice(previous.paren_signatures.get(..kept_before)?);
    paren_signatures.extend(
        region_ranges
            .iter()
            .zip(&region.paren_signatures)
            .filter(|&(range, _)| in_region(range))
            .map(|(_, signature)| *signature),
    );
    paren_signatures.extend_from_slice(previous.paren_signatures.get(kept_after..)?);
    // The same for the meta-commands before each statement, except that the region's last
    // statement takes the region's. The meta-command before the region's first statement is
    // outside the change, as there are `EDIT_CONTEXT_STATEMENTS` statements between them and
    // the change. The one before its last statement is too, but whether it is one can depend on
    // the change: a line that is `\.` ends the COPY data of a COPY statement anywhere before it,
    // and is a meta-command where there's none, as after `copy` → `opy`. If the text holds such a
    // line, the region starts where the lexer is fresh and lexes as the whole text up to its end,
    // so its value is the whole text's.
    let ends_region = |range: &TextRange| last < ranges.len() && range.start() == new_high;
    let mut after_meta_command = Vec::with_capacity(ranges.len() + region_ranges.len());
    after_meta_command.extend_from_slice(previous.after_meta_command.get(..kept_before)?);
    after_meta_command.extend(
        region_ranges
            .iter()
            .zip(&region.after_meta_command)
            .filter(|&(range, _)| in_region(range) || ends_region(range))
            .map(|(_, after_meta_command)| *after_meta_command),
    );
    let meta_kept_after = if last < ranges.len() {
        kept_after + 1
    } else {
        kept_after
    };
    after_meta_command.extend_from_slice(previous.after_meta_command.get(meta_kept_after..)?);
    debug_assert_eq!(after_meta_command.len(), paren_signatures.len());

    let mut result_ranges = Vec::with_capacity(ranges.len() + region_ranges.len());
    result_ranges.extend_from_slice(ranges.get(..kept_before)?);
    result_ranges.extend(region_ranges.into_iter().filter(|range| in_region(range)));
    for range in ranges.get(kept_after..)? {
        result_ranges.push(shift(*range)?);
    }

    // The same for the errors: the old ones before `low`, the region's in `low..new_high`, and
    // the old ones from `old_high` on, shifted. An error without a span can't be placed, so the
    // whole file is split instead. The errors of the lexer come first, as in `split`, so the two
    // kinds are placed separately.
    let place = |errors: &[SplitDiagnostic], region: &[SplitDiagnostic]| {
        let mut placed = Vec::new();
        for error in errors {
            if error.span()?.end() <= low {
                placed.push(error.clone());
            }
        }
        for error in region {
            let span = error.span()? + offset;
            if span.start() >= low && span.end() <= new_high {
                placed.push(error.clone().with_span(span));
            }
        }
        for error in errors {
            let span = error.span()?;
            if span.start() >= old_high {
                placed.push(error.clone().with_span(shift(span)?));
            }
        }
        Some(placed)
    };
    let (old_lex, old_split) = previous.errors.split_at(previous.lex_errors);
    let (region_lex, region_split) = region.errors.split_at(region.lex_errors);
    let mut errors = place(old_lex, region_lex)?;
    let lex_errors = errors.len();
    errors.extend(place(old_split, region_split)?);

    // The recovered statements of the region, its edges too, are those of the region's split:
    // the region starts and ends between ranges of the first pass.
    let mut recovered_starts = Vec::with_capacity(previous.recovered_starts.len());
    recovered_starts.extend(
        previous
            .recovered_starts
            .iter()
            .copied()
            .take_while(|&recovered| recovered < offset),
    );
    recovered_starts.extend(
        region
            .recovered_starts
            .iter()
            .map(|&recovered| recovered + offset),
    );
    for &recovered in &previous.recovered_starts {
        if usize::from(recovered) >= old_region_end {
            recovered_starts.push(shift(TextRange::empty(recovered))?.start());
        }
    }

    // The same for the COPY data: the old before the region, the region's, and the old after
    // the region, shifted. COPY data is between statements, so none crosses an edge.
    let mut copy_data = Vec::with_capacity(previous.copy_data.len() + region.copy_data.len());
    copy_data.extend(
        previous
            .copy_data
            .iter()
            .copied()
            .take_while(|data| usize::from(data.end()) <= start),
    );
    copy_data.extend(region.copy_data.iter().map(|&data| data + offset));
    for &data in &previous.copy_data {
        if usize::from(data.start()) >= old_region_end {
            copy_data.push(shift(data)?);
        }
    }

    // The same for the `;` in a `BEGIN … END` block, which the text holds only if it can hold
    // COPY data: the region's are those of its lex from a fresh lexer above, and after the
    // region, the lexer reads them as before.
    let mut block_semicolons =
        Vec::with_capacity(previous.block_semicolons.len() + region_block_semicolons.len());
    block_semicolons.extend(
        previous
            .block_semicolons
            .iter()
            .copied()
            .take_while(|&semicolon| usize::from(semicolon) < start),
    );
    block_semicolons.extend(region_block_semicolons);
    for &semicolon in &previous.block_semicolons {
        if usize::from(semicolon) >= old_region_end {
            block_semicolons.push(shift(TextRange::empty(semicolon))?.start());
        }
    }

    Some(Some(SplitResult {
        ranges: result_ranges,
        errors,
        lex_errors,
        copy_data,
        block_semicolons,
        recovered_starts,
        paren_signatures,
        after_meta_command,
        has_copy_end: previous.has_copy_end,
    }))
}

/// Splits `lexed`, see [`Splitter::new`]. With `verdicts`, the pass parses statements through
/// them, with `lexed` at the offset in the text they are for.
fn split_pass(
    lexed: &Lexed,
    blank_line_is_boundary: bool,
    hold_back: HoldBack,
    verdicts: Option<(&mut ParseVerdicts, TextSize)>,
) -> PassResult {
    let mut splitter = Splitter::new(lexed, blank_line_is_boundary, hold_back, verdicts);

    let _ = source(&mut splitter);

    splitter.finish()
}

/// Whether PostgreSQL can parse `fragment`.
///
/// Named parameters are normalized to positional ones first: libpg_query reads
/// `$id` as an unterminated dollar-quote and rejects it, so the workspace
/// applies the same normalization before parsing. If the normalized fragment
/// doesn't parse, the fragment as written is tried too: what the lexer takes
/// for a named parameter can be an operator, e.g. the `@` in `a 'x' @b`.
///
/// `split_with_parser` runs the raw parser without deserializing the protobuf
/// AST, which is all that is needed to answer this question.
fn parses(fragment: &str) -> bool {
    #[cfg(feature = "testing")]
    testing::ParseCost::count_normalized(fragment);
    parses_normalized(fragment, &convert_to_positional_params(fragment))
}

/// Whether PostgreSQL can parse `fragment`, given `normalized`, the fragment with its named
/// parameters made positional, see [`parses`].
fn parses_normalized(fragment: &str, normalized: &str) -> bool {
    #[cfg(feature = "testing")]
    testing::ParseCost::count(fragment);
    pgls_query::split_with_parser(normalized).is_ok()
        || (normalized != fragment && pgls_query::split_with_parser(fragment).is_ok())
}

/// Whether the first of the `pieces` of `fragment` is a `CREATE SCHEMA` that already has schema
/// elements, which the pieces after its blank lines continue.
///
/// Every schema element starts with `CREATE` or `GRANT`, so if the whole fragment parses, Postgres
/// reads the pieces after the first as more elements of the schema, even though each is a valid
/// statement on its own. A `CREATE SCHEMA` without elements before the blank line is still split
/// from what follows it: that is a half-written file missing a `;`, not a schema.
///
/// Only looks at the tokens of the first piece, which are already lexed.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1574-L1594
fn continues_schema_elements(fragment: &Lexed, pieces: &[TextRange]) -> bool {
    let [first, _, ..] = pieces else {
        return false;
    };

    let mut tokens = (0..fragment.len())
        .take_while(|&idx| fragment.range(idx).end() <= first.end())
        .map(|idx| fragment.kind(idx))
        .filter(|kind| !TRIVIA_TOKENS.contains(kind) && *kind != SyntaxKind::LINE_ENDING);

    tokens.next() == Some(SyntaxKind::CREATE_KW)
        && tokens.next() == Some(SyntaxKind::SCHEMA_KW)
        && tokens.any(|kind| matches!(kind, SyntaxKind::CREATE_KW | SyntaxKind::GRANT_KW))
}

/// The verdicts of [`parses`] on the pieces of one range of the text that [`split`] recovers,
/// ordered by range. The recovery splits the range again and again, and asks about the same
/// pieces each time; with them, each piece is parsed once. They are dropped with the range.
///
/// The range is normalized once, and a piece is parsed as its slice of it: normalizing a piece on
/// its own would lex it again, which costs more than Postgres' parse, which stops at the first
/// error. A named parameter is normalized by the range around it, then, not by the piece: the
/// parameters are numbered through the range, so in a piece after nine others `$a` stands for an
/// identifier, as `$10` doesn't fit. The range is normalized as [`parses`] would on its own, not as
/// a part of the text, so its verdicts don't depend on the text around it, which [`split_edited`]
/// relies on: an unclosed `[` statements before it would leave its `:id` as written.
///
/// Cost: a walk over the tokens of the range to normalize it, a binary search per question, and
/// per piece parsed an insertion into the verdicts, one per piece parsed so far in the range.
#[derive(Debug)]
pub(crate) struct ParseVerdicts {
    /// Where the range starts in the text.
    start: TextSize,
    /// The text of the range with its named parameters made positional, `None` if that's the
    /// text itself.
    normalized: Option<String>,
    verdicts: Vec<(TextRange, bool)>,
}

impl ParseVerdicts {
    /// The verdicts on the pieces of `range`, which `lexed` is the tokens of.
    pub(crate) fn new(range: TextRange, lexed: &Lexed) -> Self {
        let normalized = NamedParameterConversion::of(lexed).sql;
        debug_assert_eq!(TextSize::of(&normalized), range.len());
        #[cfg(feature = "testing")]
        testing::ParseCost::count_normalized(&normalized);
        let changed = normalized != lexed.text_between(0, lexed.len());
        Self {
            start: range.start(),
            normalized: changed.then_some(normalized),
            verdicts: Vec::new(),
        }
    }

    /// Whether PostgreSQL can parse `text`, the text at `range`, see [`parses`].
    pub(crate) fn parses(&mut self, range: TextRange, text: &str) -> bool {
        debug_assert_eq!(range.len(), TextSize::of(text));
        let key = (range.start(), range.end());
        match self
            .verdicts
            .binary_search_by_key(&key, |(range, _)| (range.start(), range.end()))
        {
            Ok(at) => self.verdicts.get(at).is_some_and(|&(_, verdict)| verdict),
            Err(at) => {
                let verdict = match &self.normalized {
                    None => parses_normalized(text, text),
                    Some(normalized) => {
                        let piece = range.checked_sub(self.start).and_then(|piece| {
                            normalized.get(std::ops::Range::<usize>::from(piece))
                        });
                        debug_assert!(piece.is_some(), "{range:?} outside of its range");
                        match piece {
                            Some(normalized) => parses_normalized(text, normalized),
                            None => parses(text),
                        }
                    }
                };
                self.verdicts.insert(at, (range, verdict));
                verdict
            }
        }
    }

    /// The verdict on `range`, if [`ParseVerdicts::parses`] parsed it.
    fn verdict(&self, range: TextRange) -> Option<bool> {
        let key = (range.start(), range.end());
        let at = self
            .verdicts
            .binary_search_by_key(&key, |(range, _)| (range.start(), range.end()))
            .ok()?;
        self.verdicts.get(at).map(|&(_, verdict)| verdict)
    }
}

/// The parses of the statements with a keyword after an operand in one range of
/// [`SplitResult::push_split_at_operand_keywords`]: at most [`OPERAND_KEYWORD_PARSES_MAX`], each
/// of at most [`OPERAND_KEYWORD_STATEMENT_LEN_MAX`] bytes, so at most their product in bytes per
/// range, whatever its length.
#[derive(Debug, Default)]
struct OperandKeywordParses {
    parses: usize,
    /// Whether a statement was beyond the limits. Then the rest of the range is cut at every
    /// keyword after an operand.
    beyond_limits: bool,
}

impl OperandKeywordParses {
    /// Whether PostgreSQL can parse `text`, the text at `range`, through `verdicts`, or `None`
    /// beyond the limits. A verdict that `verdicts` already has costs no parse, and counts for
    /// neither limit. Without a verdict, a statement held back at a keyword after an operand is
    /// taken not to parse, and one cut at it to start a statement.
    fn parses(
        &mut self,
        verdicts: &mut ParseVerdicts,
        range: TextRange,
        text: &str,
    ) -> Option<bool> {
        if let Some(verdict) = verdicts.verdict(range) {
            return Some(verdict);
        }
        if text.len() > OPERAND_KEYWORD_STATEMENT_LEN_MAX
            || self.parses == OPERAND_KEYWORD_PARSES_MAX
        {
            if !self.beyond_limits {
                tracing::debug!(
                    "push_split_at_operand_keywords: cutting the rest at every keyword after an \
                     operand at a statement of {} bytes, beyond {OPERAND_KEYWORD_PARSES_MAX} \
                     parses or {OPERAND_KEYWORD_STATEMENT_LEN_MAX} bytes",
                    text.len()
                );
            }
            self.beyond_limits = true;
            return None;
        }
        self.parses += 1;
        Some(verdicts.parses(range, text))
    }
}

/// Whether splitting `fragment` on its blank lines yields more than one piece,
/// each a valid statement on its own. The `pieces` are parsed through `verdicts`, with `fragment`
/// at `offset` of the text.
///
/// This is what a missing `;` between two statements looks like. Without the
/// check, `SELECT ... FROM t` followed by a blank line and `BEGIN;` would be
/// kept whole, because PostgreSQL happily reads `BEGIN` as a table alias.
///
/// A piece after the first that starts with `(` continues the one before it, though: in a
/// fragment that parses, Postgres reads it as the subquery of `EXISTS` or the arguments of a
/// call, e.g. `WHERE exists` and `(SELECT 1)` each parse, `exists` being a column.
fn splits_into_valid_statements(
    fragment: &str,
    pieces: &[TextRange],
    verdicts: &mut ParseVerdicts,
    offset: TextSize,
) -> bool {
    pieces.len() > 1
        && !pieces
            .iter()
            .skip(1)
            .any(|piece| fragment[*piece].starts_with('('))
        && pieces
            .iter()
            .all(|piece| verdicts.parses(*piece + offset, &fragment[*piece]))
}

#[cfg(test)]
mod tests {
    use diagnostics::SplitDiagnostic;
    use ntest::timeout;
    use pgls_text_size::TextRange;

    use super::*;

    struct Tester {
        input: String,
        result: SplitResult,
    }

    impl From<&str> for Tester {
        fn from(input: &str) -> Self {
            let result = split(input);
            assert_eq!(result.lexer_difference(input), None, "{input:?}");
            Tester {
                result,
                input: input.to_string(),
            }
        }
    }

    /// The debug logs written while [`Tester::with_logs`] splits.
    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Tester {
        /// Splits `input` like [`Tester::from`], and returns the debug logs of the split too.
        fn with_logs(input: &str) -> (Self, String) {
            let logs = Logs::default();
            let writer = logs.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            let tester = tracing::subscriber::with_default(subscriber, || Tester::from(input));
            let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            (tester, logs)
        }

        fn assert_single_statement(&self) -> &Self {
            assert_eq!(
                self.result.ranges.len(),
                1,
                "Expected a single statement for input {}, got {}: {:?}",
                self.input,
                self.result.ranges.len(),
                self.result
                    .ranges
                    .iter()
                    .map(|r| &self.input[*r])
                    .collect::<Vec<_>>()
            );
            self
        }

        fn assert_no_errors(&self) -> &Self {
            assert!(
                self.result.errors.is_empty(),
                "Expected no errors, got {}: {:?}",
                self.result.errors.len(),
                self.result.errors
            );
            self
        }

        fn expect_statements(&self, expected: Vec<&str>) -> &Self {
            assert_eq!(
                self.result.ranges.len(),
                expected.len(),
                "Expected {} statements for input\n{}\ngot {}:\n{:?}",
                expected.len(),
                self.input,
                self.result.ranges.len(),
                self.result
                    .ranges
                    .iter()
                    .map(|r| &self.input[*r])
                    .collect::<Vec<_>>()
            );

            for (range, expected) in self.result.ranges.iter().zip(expected.iter()) {
                assert_eq!(*expected, self.input[*range].to_string());
            }

            assert!(
                self.result.ranges.is_sorted_by_key(|r| r.start()),
                "Ranges are not sorted"
            );

            self
        }

        fn expect_errors(&self, expected: Vec<SplitDiagnostic>) -> &Self {
            assert_eq!(
                self.result.errors.len(),
                expected.len(),
                "Expected {} errors, got {}: {:?}",
                expected.len(),
                self.result.errors.len(),
                self.result.errors
            );

            for (err, expected) in self.result.errors.iter().zip(expected.iter()) {
                assert_eq!(expected, err);
            }

            self
        }
    }

    #[test]
    fn explain_statements() {
        let single_statements = vec![
            "EXPLAIN SELECT 1;",
            "explain select 1;",
            "EXPLAIN ANALYZE VERBOSE SELECT * FROM contact;",
            "EXPLAIN ANALYSE SELECT * FROM contact;",
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) UPDATE contact SET name = 'x';",
            "EXPLAIN INSERT INTO contact (id) VALUES (1);",
            "EXPLAIN DELETE FROM contact WHERE id = 1;",
            "EXPLAIN WITH x AS (SELECT 1) SELECT * FROM x;",
            "EXPLAIN CREATE TABLE contact_copy AS SELECT * FROM contact;",
            "EXPLAIN VALUES (1);",
        ];

        for stmt in single_statements {
            Tester::from(stmt).expect_statements(vec![stmt]);
        }

        Tester::from("EXPLAIN SELECT 1; SELECT 2;")
            .expect_statements(vec!["EXPLAIN SELECT 1;", "SELECT 2;"]);

        Tester::from("explain select 1\nselect 2")
            .expect_statements(vec!["explain select 1", "select 2"]);

        Tester::from("explain select 1\n\nselect 2")
            .expect_statements(vec!["explain select 1", "select 2"]);

        // explain is an unreserved keyword and remains usable as an identifier
        Tester::from("SELECT explain FROM contact;")
            .expect_statements(vec!["SELECT explain FROM contact;"]);

        // A query in parentheses rather than the options, so the `select` after it starts a
        // statement.
        Tester::from("explain(SELECT)select").expect_statements(vec!["explain(SELECT)", "select"]);
        Tester::from("explain ((select 1)) select 2")
            .expect_statements(vec!["explain ((select 1))", "select 2"]);
        Tester::from("explain (values (1)) select 2")
            .expect_statements(vec!["explain (values (1))", "select 2"]);
        Tester::from("explain (select 1) union select 2")
            .expect_statements(vec!["explain (select 1) union select 2"]);
        // `TABLE` is reserved, so `(TABLE off)` is a query rather than an option `table` set to
        // `off`. Found by the `splitter_vs_parser` fuzz target.
        Tester::from("EXPLAIN (TABLE OFF)\nSELECT 1;")
            .expect_statements(vec!["EXPLAIN (TABLE OFF)", "SELECT 1;"]);
        Tester::from("explain (table t) select 2")
            .expect_statements(vec!["explain (table t)", "select 2"]);
    }

    #[test]
    fn begin_commit() {
        Tester::from(
            "BEGIN;
SELECT 1;
COMMIT;",
        )
        .expect_statements(vec!["BEGIN;", "SELECT 1;", "COMMIT;"]);
    }

    #[test]
    fn begin_transaction_modes() {
        Tester::from(
            "BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE;
INSERT INTO t VALUES (1);
COMMIT;",
        )
        .expect_statements(vec![
            "BEGIN TRANSACTION ISOLATION LEVEL SERIALIZABLE;",
            "INSERT INTO t VALUES (1);",
            "COMMIT;",
        ]);
    }

    #[test]
    fn begin_atomic() {
        Tester::from(
            "CREATE OR REPLACE FUNCTION public.test_fn(some_in TEXT)
RETURNS TEXT
LANGUAGE sql
IMMUTABLE
STRICT
BEGIN ATOMIC
  SELECT $1 || 'foo';
END;",
        )
        .expect_statements(vec![
            "CREATE OR REPLACE FUNCTION public.test_fn(some_in TEXT)
RETURNS TEXT
LANGUAGE sql
IMMUTABLE
STRICT
BEGIN ATOMIC
  SELECT $1 || 'foo';
END;",
        ]);
    }

    #[test]
    fn begin_atomic_case_end() {
        let function = "CREATE FUNCTION f() RETURNS integer LANGUAGE sql
BEGIN ATOMIC
  SELECT CASE WHEN true THEN 1 ELSE 2 END;
END;";
        Tester::from(function)
            .assert_no_errors()
            .expect_statements(vec![function]);

        // nested CASE, and a CASE in a later statement of the body
        let function = "CREATE FUNCTION f(x integer) RETURNS integer LANGUAGE sql
BEGIN ATOMIC
  SELECT 1;
  SELECT CASE WHEN x > 0 THEN CASE WHEN x > 10 THEN 2 ELSE 1 END ELSE (CASE x WHEN 0 THEN 0 END) END;
END;";
        Tester::from(function)
            .assert_no_errors()
            .expect_statements(vec![function]);

        // several functions, each followed by another statement
        let first = "CREATE FUNCTION f() RETURNS integer LANGUAGE sql
BEGIN ATOMIC
  SELECT CASE WHEN true THEN 1 END;
END;";
        let second = "CREATE PROCEDURE p() LANGUAGE sql
BEGIN ATOMIC
  INSERT INTO t VALUES (CASE WHEN true THEN 1 END);
  DELETE FROM t WHERE CASE WHEN id > 1 THEN true ELSE false END;
END;";
        Tester::from(format!("{first}\n{second}\nSELECT 1;\nCOMMIT;").as_str())
            .assert_no_errors()
            .expect_statements(vec![first, second, "SELECT 1;", "COMMIT;"]);
    }

    #[test]
    fn begin_atomic_keywords_as_labels() {
        // `end`, `case` and `begin` as column names and labels do not open or close the body
        let function = "CREATE FUNCTION f() RETURNS integer LANGUAGE sql
BEGIN ATOMIC
  SELECT t.end + t.case FROM t;
  SELECT 1 AS end, 2 AS case;
  SELECT begin FROM t;
END;";
        Tester::from(format!("{function}\nSELECT 1;").as_str())
            .assert_no_errors()
            .expect_statements(vec![function, "SELECT 1;"]);

        Tester::from("SELECT 1 AS case, t.end FROM t;\nSELECT 2;")
            .expect_statements(vec!["SELECT 1 AS case, t.end FROM t;", "SELECT 2;"]);
    }

    /// `end` is a column label without `AS` too, after an expression. Found by the
    /// `splitter_vs_parser` fuzz target.
    #[test]
    fn begin_atomic_end_as_a_bare_label() {
        for function in [
            "CREATE FUNCTION e() BEGIN ATOMIC\nSELECT t end;END",
            "CREATE FUNCTION e() BEGIN ATOMIC SELECT CASE WHEN a THEN b END end; END;",
            "CREATE FUNCTION e() BEGIN ATOMIC END;",
        ] {
            Tester::from(format!("{function}\nSELECT 1;").as_str())
                .assert_no_errors()
                .expect_statements(vec![function, "SELECT 1;"]);
        }
    }

    /// A statement of a `BEGIN ATOMIC` body can be a function with a `BEGIN ATOMIC` body of its
    /// own, whose `END` closed the outer one. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn begin_atomic_nested() {
        for function in [
            "CREATE FUNCTION _()BEGIN ATOMIC\nCREATE FUNCTION f()BEGIN ATOMIC END;END",
            "CREATE FUNCTION f() BEGIN ATOMIC SELECT 1; CREATE FUNCTION g() BEGIN ATOMIC SELECT 2; END; SELECT 3; END;",
        ] {
            Tester::from(format!("{function}\nSELECT 1;").as_str())
                .assert_no_errors()
                .expect_statements(vec![function, "SELECT 1;"]);
        }
    }

    /// `case` is a column label without `AS` after an expression, and opens no `CASE ... END`
    /// block there, which took every statement up to the next `end`.
    #[test]
    fn case_as_a_bare_label() {
        for (first, next) in [
            ("select x case", "select a from t"),
            ("select x case;", "select a from t;"),
            ("select f(x) case", "update t set a = 1"),
            ("select 'a' case", "select case when a then 1 end from t"),
            (
                "CREATE FUNCTION e() BEGIN ATOMIC SELECT x case; END;",
                "SELECT 1;",
            ),
        ] {
            Tester::from(format!("{first}\n{next}").as_str()).expect_statements(vec![first, next]);
        }
    }

    /// A keyword that is an expression on its own, like `null` or `current_user`, is an operand
    /// too, so a `case` after it is a column label. It took the statements after it up to the
    /// next `end`, across `;`. Found by the grammar's rule-pair sentences.
    #[test]
    fn case_as_a_bare_label_after_a_keyword_operand() {
        for (first, next) in [
            ("select null case", "select 1"),
            ("select null case;", "select a from t;"),
            ("select true case", "update t set a = 1"),
            ("select false case;", "select 1;"),
            ("select current_date case", "select 1"),
            ("select current_user case;", "select 1;"),
            ("select localtimestamp case", "select 1"),
        ] {
            Tester::from(format!("{first}\n{next}").as_str()).expect_statements(vec![first, next]);
        }
    }

    /// A `;` outside `BEGIN ATOMIC` ends the statement even in a `CASE`, as no expression holds a
    /// `;`. A `case` after a keyword that is a name, e.g. `before`, or after `default` opened a
    /// block that took the statements after it up to the next `end`, and so did a `CASE` still
    /// being written.
    #[test]
    fn semicolon_ends_an_open_case() {
        for (first, next) in [
            ("select before case;", "select 1;"),
            ("select default case;", "update t set a = 1;"),
            ("select case when a\nselect 1;", "select 2;"),
        ] {
            Tester::from(format!("{first}\n{next}").as_str()).expect_statements(vec![first, next]);
        }
    }

    /// A statement keyword after a finished statement ends an open `CASE` outside `BEGIN
    /// ATOMIC`, as a statement that ends in an open `CASE` doesn't parse. A `case` after a keyword
    /// that is a name, e.g. the column `int` in `select#int case`, opened a block that took the
    /// statement after it up to the next `;`. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keyword_ends_an_open_case() {
        for (first, next) in [
            ("select#int case", "SELECT ''"),
            ("select before case from t", "select 1;"),
            ("select before case", "create table t ();"),
            ("select class case", "INSERT INTO t SELECT 1;"),
            ("select before case from t", "update t set a = 1"),
            ("select before case", "delete from t;"),
            ("select before case", "alter table t add c int;"),
            (
                "select before case",
                "with x as (select 1) select * from x;",
            ),
            (
                "select case when a then b end case",
                "insert into t select 1;",
            ),
        ] {
            Tester::from(format!("{first}\n{next}").as_str()).expect_statements(vec![first, next]);
        }
        for sql in [
            "select case when insert then 1 end from t;",
            "select case when update between 1 and 2 then 1 end from t;",
            "select case when a\ninsert into t select 1;",
        ] {
            Tester::from(sql).assert_single_statement();
        }
        Tester::from("select case when a in (select 1) then (select 2) end from t\nselect 1")
            .expect_statements(vec![
                "select case when a in (select 1) then (select 2) end from t",
                "select 1",
            ]);
    }

    #[test]
    fn nested_case() {
        Tester::from(
            "SELECT CASE WHEN a THEN CASE WHEN b THEN 1 END ELSE 2 END FROM t
SELECT 1",
        )
        .expect_statements(vec![
            "SELECT CASE WHEN a THEN CASE WHEN b THEN 1 END ELSE 2 END FROM t",
            "SELECT 1",
        ]);
    }

    #[test]
    fn ts_with_timezone() {
        Tester::from("alter table foo add column bar timestamp with time zone;").expect_statements(
            vec!["alter table foo add column bar timestamp with time zone;"],
        );
    }

    #[test]
    fn test_for_no_key_update() {
        Tester::from(
            "SELECT 1 FROM assessments AS a WHERE a.id = $assessment_id FOR NO KEY UPDATE;",
        )
        .expect_statements(vec![
            "SELECT 1 FROM assessments AS a WHERE a.id = $assessment_id FOR NO KEY UPDATE;",
        ]);
    }

    #[test]
    fn test_crash_eof() {
        Tester::from("CREATE INDEX \"idx_analytics_read_ratio\" ON \"public\".\"message\" USING \"btree\" (\"inbox_id\", \"timestamp\") INCLUDE (\"status\") WHERE (\"is_inbound\" = false and channel_type not in ('postal'', 'sms'));")
            .expect_statements(vec![
                "CREATE INDEX \"idx_analytics_read_ratio\" ON \"public\".\"message\" USING \"btree\" (\"inbox_id\", \"timestamp\") INCLUDE (\"status\") WHERE (\"is_inbound\" = false and channel_type not in ('postal'', 'sms'));",
            ]);
    }

    #[test]
    #[timeout(1000)]
    fn basic() {
        Tester::from("select 1 from contact; select 1;")
            .expect_statements(vec!["select 1 from contact;", "select 1;"]);
    }

    #[test]
    fn no_semicolons() {
        Tester::from("select 1 from contact\nselect 1")
            .expect_statements(vec!["select 1 from contact", "select 1"]);
    }

    #[test]
    fn grant() {
        let stmts = vec![
            "GRANT SELECT ON TABLE \"public\".\"my_table\" TO \"my_role\";",
            "GRANT UPDATE ON TABLE \"public\".\"my_table\" TO \"my_role\";",
            "GRANT DELETE ON TABLE \"public\".\"my_table\" TO \"my_role\";",
            "GRANT INSERT ON TABLE \"public\".\"my_table\" TO \"my_role\";",
            "GRANT CREATE ON SCHEMA \"public\" TO \"my_role\";",
            "GRANT ALL PRIVILEGES ON DATABASE \"my_database\" TO \"my_role\";",
            "GRANT USAGE ON SCHEMA \"public\" TO \"my_role\";",
            "GRANT EXECUTE ON FUNCTION \"public\".\"my_function\"() TO \"my_role\";",
            "GRANT REFERENCES ON TABLE \"public\".\"my_table\" TO \"my_role\";",
            "GRANT SELECT, UPDATE ON ALL TABLES IN SCHEMA \"public\" TO \"my_role\";",
            "GRANT SELECT, INSERT ON public.users TO anon WITH GRANT OPION GRANTED BY owner;",
            "GRANT owner, admin to anon WITH ADMIN;",
        ];

        for stmt in stmts {
            Tester::from(stmt).expect_statements(vec![stmt]);
        }
    }

    #[test]
    fn revoke() {
        Tester::from("revoke delete on table \"public\".\"voice_call\" from \"anon\";")
            .expect_statements(vec![
                "revoke delete on table \"public\".\"voice_call\" from \"anon\";",
            ]);

        Tester::from("revoke select on table \"public\".\"voice_call\" from \"anon\";")
            .expect_statements(vec![
                "revoke select on table \"public\".\"voice_call\" from \"anon\";",
            ]);

        Tester::from("revoke update on table \"public\".\"voice_call\" from \"anon\";")
            .expect_statements(vec![
                "revoke update on table \"public\".\"voice_call\" from \"anon\";",
            ]);

        Tester::from("revoke insert on table \"public\".\"voice_call\" from \"anon\";")
            .expect_statements(vec![
                "revoke insert on table \"public\".\"voice_call\" from \"anon\";",
            ]);
    }

    #[test]
    fn double_newlines() {
        Tester::from("select 1 from contact\n\nselect 1\n\nselect 3").expect_statements(vec![
            "select 1 from contact",
            "select 1",
            "select 3",
        ]);
    }

    #[test]
    fn single_newlines() {
        Tester::from("select 1\nfrom contact\n\nselect 3")
            .expect_statements(vec!["select 1\nfrom contact", "select 3"]);
    }

    #[test]
    fn alter_column() {
        Tester::from("alter table users alter column email drop not null;")
            .expect_statements(vec!["alter table users alter column email drop not null;"]);
    }

    #[test]
    fn insert_expect_error() {
        Tester::from("\ninsert select 1\n\nselect 3")
            .expect_statements(vec!["insert select 1", "select 3"])
            .expect_errors(vec![SplitDiagnostic::new(
                "Expected \"INTO\"",
                TextRange::new(8.into(), 14.into()),
            )]);
    }

    #[test]
    fn command_between_not_starting() {
        Tester::from("select 1\n      \\com test\nselect 2")
            .expect_statements(vec!["select 1", "select 2"]);
    }

    #[test]
    fn command_between() {
        Tester::from("select 1\n\\com test\nselect 2")
            .expect_statements(vec!["select 1", "select 2"]);
    }

    #[test]
    fn command_standalone() {
        Tester::from("select 1\n\n\\com test\n\nselect 2")
            .expect_statements(vec!["select 1", "select 2"]);
    }

    #[test]
    fn insert_with_select() {
        Tester::from("\ninsert into tbl (id) select 1\n\nselect 3")
            .expect_statements(vec!["insert into tbl (id) select 1", "select 3"]);
    }

    /// `TABLE u` is a query, so it's the query of an `INSERT INTO`, and a `SELECT` after it starts
    /// a statement. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn insert_with_table() {
        for insert in [
            "insert into t table u",
            "insert into t (a) table u",
            "insert into t table only u",
            "insert into t table u *",
            "insert into t overriding system value table s.u",
            "with c as (select 1) insert into t table u",
            "insert into t (table u)",
            "with c as (select 1) (table u)",
            "create table t as table u",
        ] {
            Tester::from(format!("{insert}\nselect a").as_str())
                .expect_statements(vec![insert, "select a"]);
        }
        Tester::from("insert into s.table select 1")
            .expect_statements(vec!["insert into s.table select 1"]);
    }

    /// `TABLE u` or `VALUES (...)` after CTEs is the query of a statement that takes one, so a
    /// `SELECT` after it starts a statement. Found by `LrParser::rule_chain_sentences`.
    #[test]
    fn embedded_cte_query_without_query_keyword() {
        for query in ["table u", "values (1)", "values (1) order by 1"] {
            for statement in [
                "create view v as",
                "create table t as",
                "create materialized view v as",
                "prepare p as",
                "declare c cursor for",
                "create rule r as on insert to t do also",
                "insert into t",
                "insert into t (a)",
                "insert into t overriding user value",
            ] {
                let statement = format!("{statement} with c as (select 1) {query}");
                Tester::from(format!("{statement}\nselect a").as_str())
                    .expect_statements(vec![statement.as_str(), "select a"]);
            }
        }
        // A column `values` of `SEARCH` is no query.
        let search = "create view v as with recursive c (values) as (select 1) \
                      search depth first by values set s select 1";
        Tester::from(search).expect_statements(vec![search]);
    }

    #[test]
    fn insert_with_cte() {
        let insert = "INSERT INTO target (id)
WITH source AS (
    SELECT 1 AS id
)
SELECT id FROM source;";
        let input = format!(
            "{insert}
SELECT 2;"
        );

        Tester::from(input.as_str())
            .expect_statements(vec![insert, "SELECT 2;"])
            .assert_no_errors();
    }

    #[test]
    fn create_as_with_cte() {
        let create_statements = [
            "CREATE TABLE target AS",
            "CREATE MATERIALIZED VIEW target AS",
            "CREATE VIEW target AS",
        ];

        for create_as in create_statements {
            let create = format!(
                "{create_as}
WITH cte AS (
    SELECT 1 AS id
)
SELECT id FROM cte;"
            );
            let input = format!(
                "{create}
SELECT 2;"
            );

            Tester::from(input.as_str())
                .expect_statements(vec![create.as_str(), "SELECT 2;"])
                .assert_no_errors();
        }
    }

    #[test]
    fn create_view_with_options_as_cte() {
        Tester::from(
            "CREATE VIEW target WITH (security_invoker) AS
WITH cte AS (
    SELECT 1 AS id
)
SELECT id FROM cte;
SELECT 2;",
        )
        .expect_statements(vec![
            "CREATE VIEW target WITH (security_invoker) AS
WITH cte AS (
    SELECT 1 AS id
)
SELECT id FROM cte;",
            "SELECT 2;",
        ])
        .assert_no_errors();
    }

    #[test]
    fn create_as_with_values_cte() {
        let create = "CREATE TABLE mappers.alur_zones AS
WITH
    zone_ranks (zone_alur, tension_rank) AS (
        VALUES
            ('Abis', 1),
            ('A', 2),
            ('B1', 3),
            ('B2', 4),
            ('C', 5)
    )
SELECT
    code_postal AS zip_code,
    commune,
    zone_alur
FROM apis.alur_zones;";
        let input = format!(
            "{create}
SELECT 2;"
        );

        Tester::from(input.as_str())
            .expect_statements(vec![create, "SELECT 2;"])
            .assert_no_errors();
    }

    #[test]
    fn c_style_comments() {
        Tester::from("/* this is a test */\nselect 1").expect_statements(vec!["select 1"]);
    }

    #[test]
    fn trigger_instead_of() {
        Tester::from(
            "CREATE OR REPLACE TRIGGER my_trigger
       INSTEAD OF INSERT ON my_table
       FOR EACH ROW
       EXECUTE FUNCTION my_table_trigger_fn();",
        )
        .expect_statements(vec![
            "CREATE OR REPLACE TRIGGER my_trigger
       INSTEAD OF INSERT ON my_table
       FOR EACH ROW
       EXECUTE FUNCTION my_table_trigger_fn();",
        ]);
    }

    #[test]
    fn with_recursive() {
        Tester::from(
            "
WITH RECURSIVE
  template_questions AS (
    -- non-recursive term that finds the ID of the template question (if any) for question_id
    SELECT
      tq.id,
      tq.qid,
      tq.course_id,
      tq.template_directory
    FROM
      questions AS q
      JOIN questions AS tq ON (
        tq.qid = q.template_directory
        AND tq.course_id = q.course_id
      )
    WHERE
      q.id = $question_id
      AND tq.deleted_at IS NULL
      -- required UNION for a recursive WITH statement
    UNION
    -- recursive term that references template_questions again
    SELECT
      tq.id,
      tq.qid,
      tq.course_id,
      tq.template_directory
    FROM
      template_questions AS q
      JOIN questions AS tq ON (
        tq.qid = q.template_directory
        AND tq.course_id = q.course_id
      )
    WHERE
      tq.deleted_at IS NULL
  )
SELECT
  id
FROM
  template_questions
LIMIT
  100;",
        )
        .assert_single_statement()
        .assert_no_errors();
    }

    #[test]
    fn with_check() {
        Tester::from("create policy employee_insert on journey_execution for insert to authenticated with check ((select private.organisation_id()) = organisation_id);")
            .expect_statements(vec!["create policy employee_insert on journey_execution for insert to authenticated with check ((select private.organisation_id()) = organisation_id);"]);
    }

    #[test]
    fn nested_parenthesis() {
        Tester::from(
            "create table if not exists journey_node_execution (
  id uuid default gen_random_uuid() not null primary key,

  constraint uq_node_exec unique (journey_execution_id, journey_node_id)
);",
        )
        .expect_statements(vec![
            "create table if not exists journey_node_execution (
  id uuid default gen_random_uuid() not null primary key,

  constraint uq_node_exec unique (journey_execution_id, journey_node_id)
);",
        ]);
    }

    #[test]
    fn with_cte() {
        Tester::from("with test as (select 1 as id) select * from test;")
            .expect_statements(vec!["with test as (select 1 as id) select * from test;"]);
    }

    #[test]
    fn cte_names_unreserved_keywords() {
        Tester::from(
            "WITH constraints AS (SELECT 1 AS n),
     indexes AS (SELECT 2 AS n),
     comments AS (SELECT 3 AS n),
     functions AS (SELECT 4 AS n)
SELECT * FROM constraints, indexes, comments, functions;",
        )
        .assert_single_statement()
        .assert_no_errors();

        for stmt in [
            "WITH name AS (SELECT 1) SELECT * FROM name;",
            "with source as (select 1), target as (select 2) select * from source, target;",
            "WITH RECURSIVE data(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM data WHERE n < 3) SELECT * FROM data;",
            "WITH version AS NOT MATERIALIZED (SELECT 1) SELECT * FROM version;",
            // column name keywords
            "WITH int AS (SELECT 1), values AS (SELECT 2) SELECT * FROM int, values;",
            // RECURSIVE is unreserved too
            "WITH recursive AS (SELECT 1) SELECT * FROM recursive;",
            "WITH recursive(n) AS (SELECT 1) SELECT * FROM recursive;",
            "WITH RECURSIVE recursive AS (SELECT 1) SELECT * FROM recursive;",
            "WITH \"select\" AS (SELECT 1) SELECT * FROM \"select\";",
            "CREATE VIEW v AS WITH constraints AS (SELECT 1) SELECT * FROM constraints;",
            "EXPLAIN WITH indexes AS (SELECT 1) SELECT * FROM indexes;",
        ] {
            Tester::from(stmt)
                .expect_statements(vec![stmt])
                .assert_no_errors();
        }
    }

    #[test]
    fn cte_names_reserved_keywords() {
        // reserved and type or function name keywords are no `ColId`
        for (stmt, name) in [
            ("WITH select AS (SELECT 1) SELECT 1;", 5..11),
            ("WITH left AS (SELECT 1) SELECT 1;", 5..9),
        ] {
            let result = split(stmt);
            assert_eq!(
                result.errors.first(),
                Some(&SplitDiagnostic::new(
                    "Expected an identifier",
                    TextRange::new(name.start.into(), name.end.into())
                )),
                "{stmt}"
            );
        }
    }

    #[test]
    fn with_cte_followed_by_statement() {
        Tester::from(
            "WITH cte AS (
    SELECT 1 AS id
)
SELECT id FROM cte;
SELECT 2;",
        )
        .expect_statements(vec![
            "WITH cte AS (
    SELECT 1 AS id
)
SELECT id FROM cte;",
            "SELECT 2;",
        ])
        .assert_no_errors();
    }

    #[test]
    fn case() {
        Tester::from("select case when select 2 then 1 else 0 end")
            .expect_statements(vec!["select case when select 2 then 1 else 0 end"]);
    }

    #[test]
    fn with_security_invoker() {
        Tester::from(
            "create view api.my_view with (security_invoker) as select id from public.my_table;",
        )
        .expect_statements(vec![
            "create view api.my_view with (security_invoker) as select id from public.my_table;",
        ]);
    }

    #[test]
    fn create_trigger() {
        Tester::from("alter table appointment_status add constraint valid_key check (private.strip_special_chars(key) = key and length(key) > 0 and length(key) < 60);

create trigger default_key before insert on appointment_type for each row when (new.key is null) execute procedure default_key ();

create trigger default_key before insert or update on appointment_status for each row when (new.key is null) execute procedure default_key ();

alter table deal_type add column key text not null;
")
            .expect_statements(vec!["alter table appointment_status add constraint valid_key check (private.strip_special_chars(key) = key and length(key) > 0 and length(key) < 60);",
                "create trigger default_key before insert on appointment_type for each row when (new.key is null) execute procedure default_key ();",
                "create trigger default_key before insert or update on appointment_status for each row when (new.key is null) execute procedure default_key ();",
                "alter table deal_type add column key text not null;",
            ]);
    }

    #[test]
    fn policy() {
        Tester::from("create policy employee_tokenauthed_select on provider_template_approval for select to authenticated, tokenauthed using ( select true );")
            .expect_statements(vec!["create policy employee_tokenauthed_select on provider_template_approval for select to authenticated, tokenauthed using ( select true );"]);
    }

    #[test]
    #[timeout(1000)]
    fn simple_select() {
        Tester::from(
            "
select id, name, test1231234123, unknown from co;

select 14433313331333

alter table test drop column id;

select lower('test');
",
        )
        .expect_statements(vec![
            "select id, name, test1231234123, unknown from co;",
            "select 14433313331333",
            "alter table test drop column id;",
            "select lower('test');",
        ]);
    }

    #[test]
    fn create_rule() {
        Tester::from(
            "create rule log_employee_insert as
on insert to employees
do also insert into employee_log (action, employee_id, log_time)
values ('insert', new.id, now());",
        )
        .expect_statements(vec![
            "create rule log_employee_insert as
on insert to employees
do also insert into employee_log (action, employee_id, log_time)
values ('insert', new.id, now());",
        ]);
    }

    #[test]
    fn insert_into() {
        Tester::from("randomness\ninsert into tbl (id) values (1)\nselect 3").expect_statements(
            vec!["randomness", "insert into tbl (id) values (1)", "select 3"],
        );
    }

    #[test]
    fn update() {
        Tester::from("more randomness\nupdate tbl set col = '1'\n\nselect 3").expect_statements(
            vec!["more randomness", "update tbl set col = '1'", "select 3"],
        );
    }

    #[test]
    fn delete_from() {
        Tester::from("more randomness\ndelete from test where id = 1\n\nselect 3")
            .expect_statements(vec![
                "more randomness",
                "delete from test where id = 1",
                "select 3",
            ]);
    }

    #[test]
    fn hstore_function_calls() {
        let calls = [
            "hstore(ROW(1, 2))",
            "akeys('a=>1'::hstore)",
            "skeys('a=>1'::hstore)",
            "avals('a=>1'::hstore)",
            "svals('a=>1'::hstore)",
            "hstore_to_array('a=>1'::hstore)",
            "hstore_to_matrix('a=>1'::hstore)",
            "hstore_to_json('a=>1'::hstore)",
            "hstore_to_jsonb('a=>1'::hstore)",
            "hstore_to_json_loose('a=>1'::hstore)",
            "hstore_to_jsonb_loose('a=>1'::hstore)",
            "slice('a=>1'::hstore, ARRAY['a'])",
            "each('a=>1'::hstore)",
            "exist('a=>1'::hstore, 'a')",
            "defined('a=>1'::hstore, 'a')",
            "delete(resource_attributes, 'gen_ai.system')",
            "delete('a=>1,b=>2'::hstore, ARRAY['a', 'b'])",
            "delete('a=>1,b=>2'::hstore, 'a=>1'::hstore)",
            "DeLeTe(resource_attributes, 'gen_ai.system')",
            "public.delete(resource_attributes, 'gen_ai.system')",
            "delete /* hstore */ (resource_attributes, 'gen_ai.system')",
            "populate_record(ROW(1, 2), 'f1=>42'::hstore)",
        ];

        for call in calls {
            let statement = format!("SELECT {call};");
            let tester = Tester::from(statement.as_str());
            tester
                .expect_statements(vec![statement.as_str()])
                .assert_no_errors();

            let range = tester.result.ranges[0];
            if let Err(error) = pgls_query::parse(&statement[range]) {
                panic!("Expected hstore function call to parse: {error}");
            }
        }

        Tester::from(
            "UPDATE data SET attributes = delete(attributes, 'obsolete'); DELETE FROM data;",
        )
        .expect_statements(vec![
            "UPDATE data SET attributes = delete(attributes, 'obsolete');",
            "DELETE FROM data;",
        ])
        .assert_no_errors();
    }

    #[test]
    fn with_ordinality() {
        Tester::from("insert into table (col) select 1 from other t cross join lateral jsonb_array_elements(t.buttons) with ordinality as a(b, nr) where t.buttons is not null;").expect_statements(vec!["insert into table (col) select 1 from other t cross join lateral jsonb_array_elements(t.buttons) with ordinality as a(b, nr) where t.buttons is not null;"]);
    }

    #[test]
    fn revoke_alter_system() {
        for stmt in [
            "REVOKE ALTER SYSTEM ON PARAMETER work_mem FROM my_user CASCADE;",
            "REVOKE GRANT OPTION FOR ALTER SYSTEM ON PARAMETER work_mem FROM my_user;",
            "GRANT SET, ALTER SYSTEM ON PARAMETER work_mem TO my_user;",
        ] {
            Tester::from(stmt).expect_statements(vec![stmt]);
        }
    }

    #[test]
    fn alter_extension_update() {
        Tester::from("ALTER EXTENSION hstore UPDATE TO '2.0';\nALTER EXTENSION repmgr UPDATE;")
            .expect_statements(vec![
                "ALTER EXTENSION hstore UPDATE TO '2.0';",
                "ALTER EXTENSION repmgr UPDATE;",
            ]);
    }

    #[test]
    fn empty_statement() {
        Tester::from(";select 1;;\n;\nselect 2;").expect_statements(vec!["select 1;", "select 2;"]);
    }

    #[test]
    fn revoke_create() {
        Tester::from("REVOKE CREATE ON SCHEMA public FROM introspector_postgres_user;")
            .expect_statements(vec![
                "REVOKE CREATE ON SCHEMA public FROM introspector_postgres_user;",
            ]);
    }

    #[test]
    fn unknown() {
        Tester::from("random stuff\n\nmore randomness\n\nselect 3").expect_statements(vec![
            "random stuff",
            "more randomness",
            "select 3",
        ]);
    }

    #[test]
    fn unknown_2() {
        Tester::from("random stuff\nselect 1\n\nselect 3").expect_statements(vec![
            "random stuff",
            "select 1",
            "select 3",
        ]);
    }

    #[test]
    fn merge_into() {
        Tester::from(
            "MERGE INTO course_permissions AS cp
USING (SELECT 1 AS user_id, 2 AS course_id, 'Owner'::enum_course_role AS course_role) AS data
ON (cp.course_id = data.course_id AND cp.user_id = data.user_id)
WHEN MATCHED THEN UPDATE SET course_role = data.course_role
WHEN NOT MATCHED THEN
INSERT
  (user_id, course_id, course_role)
VALUES
  (data.user_id, data.course_id, data.course_role);",
        )
        .expect_statements(vec![
            "MERGE INTO course_permissions AS cp
USING (SELECT 1 AS user_id, 2 AS course_id, 'Owner'::enum_course_role AS course_role) AS data
ON (cp.course_id = data.course_id AND cp.user_id = data.user_id)
WHEN MATCHED THEN UPDATE SET course_role = data.course_role
WHEN NOT MATCHED THEN
INSERT
  (user_id, course_id, course_role)
VALUES
  (data.user_id, data.course_id, data.course_role);",
        ]);
    }

    #[test]
    fn commas_and_newlines() {
        Tester::from(
            "
        select
            email,


        from
            auth.users;
        ",
        )
        .expect_statements(vec![
            "select\n            email,\n\n\n        from\n            auth.users;",
        ]);
    }

    #[test]
    fn does_not_panic_on_eof_expectation() {
        Tester::from("insert").expect_errors(vec![SplitDiagnostic::new(
            "Expected \"INTO\"".to_string(),
            TextRange::new(0.into(), 6.into()),
        )]);
    }

    #[test]
    fn does_not_panic_on_incomplete_statements() {
        // does not panic
        let _ = Tester::from("select case ");
    }

    #[test]
    fn with_cte_as_materialized() {
        Tester::from(
            "WITH latest AS MATERIALIZED (SELECT id FROM submissions) SELECT * FROM latest;",
        )
        .assert_single_statement()
        .assert_no_errors();
    }

    #[test]
    fn with_cte_as_not_materialized() {
        Tester::from(
            "WITH latest AS NOT MATERIALIZED (SELECT id FROM submissions) SELECT * FROM latest;",
        )
        .assert_single_statement()
        .assert_no_errors();
    }

    #[test]
    fn with_multiple_materialized_ctes() {
        Tester::from(
            "WITH a AS (SELECT 1), b AS MATERIALIZED (SELECT 2), c AS NOT MATERIALIZED (SELECT 3) SELECT * FROM a, b, c;",
        )
        .assert_single_statement()
        .assert_no_errors();
    }

    /// Regression: a backslash command without a trailing newline (so that the
    /// command runs all the way to EOF) used to cause an out-of-bounds panic in
    /// the splitter.
    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_backslash_dot_at_eof() {
        // `\.` is a valid psql command (terminator for COPY FROM STDIN).
        let _ = split("\\.");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_backslash_command_at_eof() {
        let _ = split("\\dt");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_double_backslash_at_eof() {
        let _ = split("\\\\something");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_backslash_command_with_args_at_eof() {
        let _ = split("\\com test");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_statement_followed_by_backslash_at_eof() {
        let _ = split("select 1;\n\\.");
    }

    // --- Minimal/degenerate backslash inputs (must not panic) -----------------

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_lone_backslash() {
        let _ = split("\\");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_double_backslash_alone() {
        let _ = split("\\\\");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_many_backslashes_at_eof() {
        let _ = split("\\\\\\\\");
    }

    #[test]
    #[timeout(1000)]
    fn does_not_panic_on_backslash_only_followed_by_newline() {
        let _ = split("\\\n");
    }

    // --- Backslash command at the very beginning of input ---------------------

    #[test]
    #[timeout(1000)]
    fn backslash_command_at_start_then_statement() {
        Tester::from("\\dt\nselect 1").expect_statements(vec!["select 1"]);
    }

    #[test]
    #[timeout(1000)]
    fn backslash_command_at_start_then_terminated_statement() {
        Tester::from("\\dt\nselect 1;").expect_statements(vec!["select 1;"]);
    }

    // --- Backslash command(s) in the middle of statements ---------------------

    #[test]
    #[timeout(1000)]
    fn backslash_command_between_two_statements() {
        Tester::from("select 1;\n\\dt\nselect 2;")
            .expect_statements(vec!["select 1;", "select 2;"]);
    }

    #[test]
    #[timeout(1000)]
    fn multiple_consecutive_backslash_commands_between_statements() {
        Tester::from("select 1;\n\\dt\n\\du\n\\dn\nselect 2;")
            .expect_statements(vec!["select 1;", "select 2;"]);
    }

    #[test]
    #[timeout(1000)]
    fn consecutive_backslash_commands_at_eof_do_not_panic() {
        // No trailing newline on the last command — runs to EOF.
        let _ = split("\\dt\n\\du\n\\dn");
    }

    // --- Backslash at start, middle, and end all at once ----------------------

    #[test]
    #[timeout(1000)]
    fn backslash_commands_surrounding_statements() {
        Tester::from("\\dt\nselect 1;\n\\du\nselect 2;\n\\dn")
            .expect_statements(vec!["select 1;", "select 2;"]);
    }

    #[test]
    fn meta_command_after_a_query_ends_it() {
        Tester::from("select 1 as x \\gset\nselect :x;")
            .expect_statements(vec!["select 1 as x", "select :x;"])
            .assert_no_errors();
        Tester::from("select 1\n  from t \\g out.txt\nselect 2;")
            .expect_statements(vec!["select 1\n  from t", "select 2;"]);
        Tester::from("select (1 \\gset\nselect 2;")
            .expect_statements(vec!["select (1", "select 2;"]);
    }

    #[test]
    fn meta_commands_between_statements() {
        Tester::from("\\set x 1\n\\if :x\nselect 1;\n\\else\n  select 2;\n\\endif\nselect 3;")
            .expect_statements(vec!["select 1;", "select 2;", "select 3;"])
            .assert_no_errors();
        Tester::from("\\copy t from stdin with csv\n1,2\n\\.\nselect 1;")
            .expect_statements(vec!["select 1;"]);
    }

    /// The arguments of a meta-command aren't SQL, so a quote in them opens no string.
    #[test]
    fn meta_command_arguments_are_not_sql() {
        Tester::from("\\echo don't\nselect 1;\n\\echo it's\nselect 2;")
            .expect_statements(vec!["select 1;", "select 2;"])
            .assert_no_errors();
    }

    /// `\\` ends a meta-command, and the SQL after it on the same line starts a statement.
    #[test]
    fn double_backslash_separates_meta_command_and_sql() {
        Tester::from("\\set x 1 \\\\ select :x;\nselect 2;")
            .expect_statements(vec!["select :x;", "select 2;"]);
        Tester::from("\\echo 'a \\\\ b' select 1;\nselect 2;").expect_statements(vec!["select 2;"]);
    }

    /// psql doesn't end a statement at a `;` in a `BEGIN … END` block of a function or
    /// procedure, so a `COPY … FROM STDIN` in one starts no statement, and the lines after it are
    /// SQL up to the meta-command `\.`. After the block, a COPY starts a statement again. Found
    /// by the Nightly's `splitter_vs_parser` on 2026-12-15.
    #[test]
    fn no_copy_data_after_a_copy_in_a_begin_atomic_block() {
        Tester::from(
            "create function f() returns int language sql begin atomic select 1;\ncopy t from stdin;\nselect 2;\n\\.\nend;",
        )
        .expect_statements(vec![
            "create function f() returns int language sql begin atomic select 1;\ncopy t from stdin;\nselect 2;",
            "end;",
        ]);
        Tester::from(
            "create procedure p() begin atomic select case when x then 1 end; end;\ncopy t from stdin;\n1\n\\.\nselect 1;",
        )
        .expect_statements(vec![
            "create procedure p() begin atomic select case when x then 1 end; end;",
            "copy t from stdin;",
            "select 1;",
        ]);
    }

    /// The data after `COPY … FROM STDIN` belongs to no statement, even where a row looks like
    /// SQL.
    #[test]
    fn copy_data_between_statements() {
        Tester::from(
            "COPY public.actor (actor_id, name) FROM stdin;\n1\tPENELOPE\t\\N\n2\tselect 1;\n\\.\n\nSELECT 1;",
        )
        .expect_statements(vec!["COPY public.actor (actor_id, name) FROM stdin;", "SELECT 1;"])
        .assert_no_errors();
        Tester::from("copy a from stdin;\n1\n\\.\ncopy b from stdin;\n2\n\\.\nselect 1;")
            .expect_statements(vec![
                "copy a from stdin;",
                "copy b from stdin;",
                "select 1;",
            ]);
        // Without a `\.`, the lines after it stay SQL.
        Tester::from("copy t from stdin;\nselect 1;\n")
            .expect_statements(vec!["copy t from stdin;", "select 1;"]);
        Tester::from("\\copy t from stdin\n1\n\\.\nselect 1;").expect_statements(vec!["select 1;"]);
    }

    /// psql reads the rest of a COPY's line after its data, so the `x` starts its next statement,
    /// and the second COPY, which the splitter starts at the data, is no `COPY … FROM STDIN` for
    /// psql: no data follows its `;`. Outside a routine, `begin atomic` are names, so the `;` ends
    /// the statement, and the string with a `\.` line in it is the next one. Lexed on their own,
    /// the pieces mustn't read COPY data after the `;` either (fuzz round 112).
    #[test]
    fn no_copy_data_after_a_copy_that_is_no_statement_start_for_psql() {
        Tester::from("copy t from stdin; x\n\\.\ncopy t from stdin\n\nbegin atomic;\n) '\n\\.\n'")
            .expect_statements(vec![
                "copy t from stdin;",
                "x",
                "copy t from stdin",
                "begin atomic;",
                ") '\n\\.\n'",
            ]);
    }

    // --- Blank lines inside a statement (issue #784) --------------------------

    /// A blank line inside a FROM clause is not a statement boundary.
    #[test]
    fn blank_line_inside_from() {
        Tester::from("SELECT\n\tt.a\nFROM t\n\nLEFT JOIN u ON u.a = t.a;")
            .assert_single_statement()
            .assert_no_errors();
    }

    #[test]
    fn blank_line_after_last_cte() {
        Tester::from("with a as (select 1)\n\nselect * from a;")
            .assert_single_statement()
            .assert_no_errors();
    }

    #[test]
    fn blank_line_between_ctes() {
        Tester::from("with a as (select 1),\n\nb as (select 2)\n\nselect * from a, b;")
            .assert_single_statement()
            .assert_no_errors();
    }

    /// The recovery pass still splits on blank lines when the fragment cannot
    /// be parsed, which is what keeps error recovery usable in the editor.
    #[test]
    fn blank_line_in_unparsable_sql_still_splits() {
        Tester::from("random stuff\n\nmore randomness\n\nselect 3").expect_statements(vec![
            "random stuff",
            "more randomness",
            "select 3",
        ]);
    }

    /// A blank line inside a string literal is not a boundary either.
    #[test]
    fn blank_line_in_string_literal() {
        Tester::from("select '\n\n' from t;")
            .assert_single_statement()
            .assert_no_errors();
    }

    /// libpg_query rejects named parameters, so the parse check normalizes them
    /// the same way the workspace does before parsing.
    #[test]
    fn blank_line_with_named_param() {
        Tester::from("select id\nfrom t\n\nwhere id = $some_id;")
            .assert_single_statement()
            .assert_no_errors();
    }

    /// `@b` is an operator and a name to Postgres, not a named parameter, so `a 'x' @b` is a
    /// typed literal and an operator: the fragment parses as written.
    #[test]
    fn blank_line_with_at_operator() {
        Tester::from("select a\n\n'x' @b;")
            .assert_single_statement()
            .assert_no_errors();
    }

    /// A lone `\r` ends a `--` comment, as in Postgres, so the text after it is part of the
    /// statement.
    #[test]
    fn line_comment_ends_at_a_lone_carriage_return() {
        Tester::from("select 1 -- c\rfrom t;\nselect 2;")
            .expect_statements(vec!["select 1 -- c\rfrom t;", "select 2;"])
            .assert_no_errors();
    }

    #[test]
    fn semicolon_in_comment_and_dollar_quote() {
        Tester::from("select /*;*/ 1;\nselect $$;$$;")
            .expect_statements(vec!["select /*;*/ 1;", "select $$;$$;"])
            .assert_no_errors();
    }

    /// A missing `;` must not let the next statement be swallowed as an alias:
    /// `FROM lotest_stash_values BEGIN` parses, `BEGIN` being an unreserved
    /// keyword, so the blank line is the only thing telling them apart.
    #[test]
    fn blank_line_splits_when_both_halves_are_valid_statements() {
        Tester::from("SELECT a FROM t\n\nBEGIN;")
            .expect_statements(vec!["SELECT a FROM t", "BEGIN;"]);
    }

    /// `SELECT delete FROM t` parses, but `RETURNING x` after the blank line doesn't start a
    /// statement: the only reading of the text is `SELECT` and a `DELETE` across the blank line.
    #[test]
    fn blank_line_in_a_statement_at_a_held_keyword() {
        Tester::from("SELECT DELETE FROM t\n\nRETURNING x")
            .expect_statements(vec!["SELECT", "DELETE FROM t\n\nRETURNING x"]);
        Tester::from("SELECT INSERT INTO t VALUES (1)\n\n-- c\nRETURNING x;").expect_statements(
            vec!["SELECT", "INSERT INTO t VALUES (1)\n\n-- c\nRETURNING x;"],
        );
    }

    /// A `(` that's never closed ends its statement at a blank line before a statement keyword,
    /// and the text after it is split as on its own, a blank line in a statement included.
    #[test]
    fn unclosed_parenthesis_ends_at_a_blank_line_before_a_statement_keyword() {
        Tester::from(
            "insert into t (id, name) values (1,\n\ncreate table u (id int);\n\nselect 1;",
        )
        .expect_statements(vec![
            "insert into t (id, name) values (1,",
            "create table u (id int);",
            "select 1;",
        ]);
        Tester::from("insert into t values (1,\n\ngrant select on t to r;")
            .expect_statements(vec!["insert into t values (1,", "grant select on t to r;"]);
        Tester::from("select * from t where id in (1, 2\n\nselect b\n\nfrom u;").expect_statements(
            vec!["select * from t where id in (1, 2", "select b\n\nfrom u;"],
        );
        Tester::from("with x as (\nselect 1\n\nselect * from x;")
            .expect_statements(vec!["with x as (\nselect 1", "select * from x;"]);
    }

    /// A blank line in a parenthesis that's closed, or not before a statement keyword, keeps the
    /// statement whole, and so does a statement keyword after a single line break.
    #[test]
    fn parenthesis_stays_whole_without_a_blank_line_before_a_statement_keyword() {
        Tester::from("select * from t where id in (\n\nselect id from u\n);")
            .assert_single_statement()
            .assert_no_errors();
        Tester::from("select f(1,\n\nselect 2) frm t;").assert_single_statement();
        Tester::from("create table t (\nid int,\n\nname text").assert_single_statement();
        Tester::from("insert into t values (1,\n\nx, select 2").assert_single_statement();
        Tester::from("insert into t values (1,\ncreate table u (id int);\nselect 1;")
            .assert_single_statement();
    }

    /// Only the innermost open `(` counts: a blank line in a parenthesis that's closed keeps it
    /// whole, even in one that isn't.
    #[test]
    fn unclosed_nested_parentheses() {
        Tester::from("select f(g(1,\n\nselect 2;")
            .expect_statements(vec!["select f(g(1,", "select 2;"]);
        Tester::from("select f((1,\n\nselect 2), 3,\n\nselect 4;")
            .expect_statements(vec!["select f((1,\n\nselect 2), 3,", "select 4;"]);
    }

    /// The keywords a statement can start with are those that Postgres' grammar reads first.
    #[test]
    fn first_keywords_are_those_the_grammar_reads_first() {
        let first: Vec<SyntaxKind> = pgls_tokenizer::Keyword::ALL
            .iter()
            .filter(|keyword| {
                pgls_query::LrParser::tokens(keyword.name).is_some_and(|tokens| {
                    matches!(tokens[..], [(token, _)] if pgls_query::LrParser::new().can_shift(token))
                })
            })
            .map(|keyword| Lexer::without_copy_data(keyword.name).lex().kind(0))
            .collect();
        assert_eq!(first, Splitter::FIRST_KEYWORDS);
    }

    /// `where exists` and `where f` parse, the name being a column, and so does `(select 1);`,
    /// but Postgres reads a `(` after a blank line as the subquery of `EXISTS` or the arguments
    /// of a call. A line comment before the blank line changes nothing.
    #[test]
    fn blank_line_before_a_parenthesis() {
        for sql in [
            "select * from p where exists\n\n  (select 1);",
            "select * from p t1 where exists-- x\n\n  (select 1 from p t2 where t1.a = t2.a);",
            "select * from p where not exists -- x\n-- y\n\n  (select 1);",
            "select * from p where f\n\n  ((select true));",
            "select greatest\n\n  ((select 1));",
        ] {
            Tester::from(sql)
                .assert_single_statement()
                .assert_no_errors();
        }
    }

    /// `alter`, `insert`, `update` and `delete` are unreserved, so they can name a column or a
    /// table. After a token that needs an operand they don't start a statement.
    #[test]
    fn statement_keywords_as_identifiers() {
        for sql in [
            "select * from t where update = 1;",
            "update t set delete = 1;",
            "select id, alter from t;",
            "select * from alter;",
            "select 1 +\nalter;",
            "select insert, update, delete from permissions;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
    }

    /// An unreserved statement keyword is a name unless the token after it is the one its
    /// statement needs, e.g. `INSERT INTO`. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keywords_as_names() {
        for sql in [
            "create type insert",
            "create type insert as (a int);",
            "create type update as enum ('a');",
            "create domain insert as int;",
            "create sequence insert;",
            "create index insert on t (a);",
            "create function f() returns insert language sql as 'select 1';",
            "comment on type insert is 'x';",
            "truncate insert;",
            "create type alter as (a int);",
            "select * from t update where true;",
            "select * from t alter join u on true;",
            "select * from t join u insert on true;",
            "delete from t delete where true;",
            "update t1 update set f1[:5].q2 = 43;",
            "update t update set (a, b) = (1, 2);",
            "update t update\nset set = 1, a.b = 2;",
            "with x as (select 1) update t update set a = 1;",
            "create rule r as on update to t do instead update t update set a = 1;",
            "update set set a = 1;",
            "update set s set a = 1;",
            "update t delete set a = 1;",
            "create domain update varchar(15) not null;",
            "create sequence update increment 1;",
            "create role update login;",
            "drop type update cascade;",
            "MERGE INTO t USING s insert ON t.a = s.a\n\nWHEN NOT MATCHED THEN INSERT VALUES (s.a);",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        Tester::from(
            "select * from t\nupdate only t set a = 1;\nselect * from t\nupdate set set a = 1;\nselect * from t\nalter type x rename to y;",
        )
        .expect_statements(vec![
            "select * from t",
            "update only t set a = 1;",
            "select * from t",
            "update set set a = 1;",
            "select * from t",
            "alter type x rename to y;",
        ])
        .assert_no_errors();
    }

    /// `*` at the end of an operator like `~*` needs an operand too. A `*` on its own can end a
    /// statement.
    #[test]
    fn statement_keywords_after_an_operator_ending_in_star() {
        for sql in ["select~*alter from t;", "select 'a' !~* update from t;"] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        Tester::from("select t.*\nalter table t add c int;")
            .expect_statements(vec!["select t.*", "alter table t add c int;"])
            .assert_no_errors();
    }

    /// A `*` after an operand multiplies, so it needs an operand. Found by the
    /// `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keywords_after_a_multiplication() {
        for sql in [
            "INSERT INTO tbl SELECT x, 2*INSERT INTx, NO",
            "select x * update from t;",
            "select (1) *\nalter, $1 * delete from t;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        Tester::from("select *\nalter table t add c int;")
            .expect_statements(vec!["select *", "alter table t add c int;"])
            .assert_no_errors();
    }

    /// An `insert` after an operator or a `,` is a column, not an `INSERT INTO` whose query the
    /// `select` after it would be: the `select` starts a statement. Found by the
    /// `splitter_vs_parser` fuzz target.
    #[test]
    fn select_after_an_insert_that_is_an_operand() {
        for (first, next) in [
            ("SELECT-insert into x", "select"),
            ("SeLECT g%insert into t", "select"),
            ("select a,insert into f", "select"),
            ("INSERT INTO tbl SELECT 1, 2, \nINSERT INTO tbl", "SELECT 1"),
        ] {
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
        // Also after a statement that doesn't parse, where the `select`s start statements, even
        // one whose `insert` after an operator starts a statement, which cut every statement
        // there at its `insert`.
        for (before, first, next) in [
            ("c", "select e%insert into t", "select"),
            ("c\nselect", "select e%insert into t", "select"),
            ("c\nselect", "select e+insert into t", "select 1"),
            ("-\ninsert into t select", "SELECT-insert into t", "select"),
            (
                "select -\ninsert into t values (1)",
                "select x - insert into u",
                "select 2",
            ),
        ] {
            Tester::from(format!("{before}\n{first}\n{next}").as_str())
                .expect_statements(before.lines().chain([first, next]).collect());
        }
    }

    /// An `insert` after `AS` is a column label, which makes the statement a SELECT INTO, so the
    /// `select` after it starts a statement, also in a view or a prepared statement. Only the
    /// `AS` of `PREPARE p AS` comes before an INSERT. Found by the `splitter_vs_parser` fuzz
    /// target.
    #[test]
    fn select_after_an_insert_that_is_a_column_label() {
        for (first, next) in [
            (
                "SELECT unistr('wrong: \\db99\\0061')as\nINSERT INTO combocidtest",
                "SELECT 1 LIMIT 0;",
            ),
            ("select 1 as insert into t", "with x as (select 1) select 2"),
            ("create view v as select 1 as insert into t", "select"),
            ("prepare p as select 1 as insert into t", "select"),
            (
                "prepare p as with x as (select 1) select 1 as insert into t",
                "select",
            ),
            (
                "prepare p as insert into t select 1 as insert into u",
                "select",
            ),
            ("select t.as insert into u", "select"),
        ] {
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
        for sql in [
            "prepare p as insert into t\nselect 1",
            "prepare p (int) as\n  insert into t select $1",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
    }

    /// An `as` that is a name itself, the label of `x AS as` or the column of `x.as`, comes before
    /// no query, so an INSERT, UPDATE or DELETE after it starts a statement where it can't be a
    /// column label. Found by the cut check after synthesised prefixes.
    #[test]
    fn statement_after_an_as_that_is_a_name() {
        for (first, next) in [
            ("select x as as", "update t set a = 1"),
            ("select x as as", "delete from t where a = 1"),
            ("analyse x . as", "insert into t values (1)"),
        ] {
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
    }

    /// A statement keyword after a statement that doesn't parse can be a name that finishes it,
    /// when it's followed by another statement keyword: the table `update` of `LOCK update`, rather
    /// than the start of `UPDATE update t SET a = 1`, which left `LOCK` alone. Found by the cut
    /// check after synthesised prefixes.
    #[test]
    fn statement_keyword_that_finishes_the_statement_before_it() {
        for first in [
            "lock update",
            "alter type x owner to update",
            "select x ilike x escape update",
            "fetch backward 1 update",
        ] {
            let next = "update t set a = 1";
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
        // Where the statement doesn't parse with the keyword, it starts the next one.
        Tester::from("lock\nupdate t set a = 1")
            .expect_statements(vec!["lock", "update t set a = 1"]);
    }

    /// Once a keyword after an operand starts a statement, a later one can be an operand of a
    /// statement after it: the `with` after `.` starts a statement, but the `insert` after `%`
    /// is a column of the `SELECT INTO`. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn operand_keyword_after_a_statement_cut_at_one() {
        for between in ["\n", ";\n"] {
            let select = format!("select{between}");
            Tester::from(
                format!(".with x as (select 1) cycle (1;\n{select}select s%insert into t\nselect")
                    .as_str(),
            )
            .expect_statements(vec![
                ".",
                "with x as (select 1) cycle (1;",
                select.trim_end(),
                "select s%insert into t",
                "select",
            ]);
        }
    }

    /// A keyword after an operand starts a statement that holds back a keyword after an operand
    /// itself, like the table `update` after `INTO`, if that statement parses: cut at both
    /// keywords, neither piece does. The `*` after a name is read as a multiplication, though
    /// here it's that of `RETURNING WITH (...) *`, of `DELETE FROM a *` or of `LOCK a *`. Found by
    /// the `splitter_vs_parser` fuzz target.
    #[test]
    fn operand_keyword_starting_a_statement_that_holds_back_one() {
        for first in [
            "INSERT INTO foo DEFAULT VALUES RETURNING WITH (old AS o, new AS n, old AS o) *",
            "DELETE FROM a *",
            "lock a *",
            "select * from a *",
        ] {
            let next = "INSERT INTO update VALUES (1),(2);";
            Tester::from(format!("{first}\n{next}").as_str()).expect_statements(vec![first, next]);
        }
        // Where the statement at the keyword doesn't parse, the range stays one statement.
        Tester::from("DELETE FROM a *\nINSERT INTO update VALUES (1),(").assert_single_statement();
    }

    /// Past [`OPERAND_KEYWORD_PARSES_MAX`] parses in a range, the rest is cut at every keyword
    /// after an operand: each `delete` after `+` would be a column of the `UPDATE`, but takes a
    /// parse to find out.
    #[test]
    fn operand_keywords_beyond_the_parses_of_a_range() {
        let statement = |deletes: usize| {
            format!(
                "update t set a = {}",
                "b + delete from t where a = ".repeat(deletes)
            )
        };
        let within = statement(OPERAND_KEYWORD_PARSES_MAX / 2);
        let (tester, logs) = Tester::with_logs(&within);
        tester.assert_single_statement();
        assert!(!logs.contains("operand at a statement of"), "{logs}");

        let beyond = statement(OPERAND_KEYWORD_PARSES_MAX + 1);
        let (tester, logs) = Tester::with_logs(&beyond);
        tester.expect_statements(
            std::iter::once("update t set a = b +")
                .chain(std::iter::repeat_n(
                    "delete from t where a = b +",
                    OPERAND_KEYWORD_PARSES_MAX,
                ))
                .chain(["delete from t where a ="])
                .collect(),
        );
        assert!(
            logs.contains(&format!("beyond {OPERAND_KEYWORD_PARSES_MAX} parses")),
            "{logs}"
        );
    }

    /// A statement longer than [`OPERAND_KEYWORD_STATEMENT_LEN_MAX`] isn't parsed: it's cut at
    /// its keywords after an operand, like the `insert` after `%`, a column of the `SELECT INTO`.
    #[test]
    fn operand_keywords_in_a_statement_beyond_the_length() {
        let statement = |columns: usize| format!("select {}e%insert into t", "e, ".repeat(columns));
        let within = statement(100);
        let (tester, logs) = Tester::with_logs(&format!("c\n{within}\nselect"));
        tester.expect_statements(vec!["c", &within, "select"]);
        assert!(!logs.contains("operand at a statement of"), "{logs}");

        let beyond = statement(OPERAND_KEYWORD_STATEMENT_LEN_MAX / 3);
        assert!(beyond.len() > OPERAND_KEYWORD_STATEMENT_LEN_MAX);
        let (tester, logs) = Tester::with_logs(&format!("c\n{beyond}\nselect"));
        let (select, insert) = beyond.split_at(beyond.len() - "insert into t".len());
        tester.expect_statements(vec!["c", select, insert, "select"]);
        assert!(
            logs.contains(&format!(
                "at a statement of {} bytes, beyond {OPERAND_KEYWORD_PARSES_MAX} parses or \
                 {OPERAND_KEYWORD_STATEMENT_LEN_MAX} bytes",
                beyond.len()
            )),
            "{logs}"
        );
    }

    /// Next to a `.` a keyword is a name, even a reserved one: a column label after it, a
    /// qualifier before it. After `AS` too, it's a column label.
    #[test]
    fn statement_keywords_next_to_a_dot() {
        for sql in [
            "select 1 as create from t;",
            "select testschema.select from t;",
            "select c2[2].select from t;",
            "select t.create from t;",
            "select t.with from t;",
            "select t.values from t;",
            "select t.table from t;",
            "SELECT pg_s.WITH REC$aRS",
            "create operator class alter.c for type int4 using btree as operator 1 <;",
            "create view update.v as select 1;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        // After an unfinished statement, as for the keywords after other operators.
        Tester::from("select t.\nselect 1;")
            .expect_statements(vec!["select t.", "select 1;"])
            .assert_no_errors();
        Tester::from("select t.\nwith c as (select 1) select * from c;")
            .expect_statements(vec!["select t.", "with c as (select 1) select * from c;"])
            .assert_no_errors();
    }

    /// A statement keyword after `UPDATE` is its table, e.g. a table named `update`. Found by
    /// the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keywords_as_the_table_of_an_update() {
        for sql in [
            "UPDATE UPDATE t SET a = 1;",
            "update update set a = 1;",
            "update update as u set a = 1 where current of c;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        Tester::from("select * from t for update\nupdate t set a = 1;")
            .expect_statements(vec!["select * from t for update", "update t set a = 1;"])
            .assert_no_errors();
    }

    /// A statement keyword after `OVER` is the name of a window. Found by the
    /// `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keywords_as_window_names() {
        for sql in [
            "select count(*) over delete from t window delete as ();",
            "select count(*) over update from t;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
    }

    /// A statement keyword where the grammar takes a name, after the start of a statement that
    /// doesn't parse on its own, is the name. Found by the sweep over the grammar positions of
    /// the regression statements.
    #[test]
    fn statement_keywords_as_names_after_unfinished_statements() {
        for sql in [
            "DECLARE update SCROLL CURSOR FOR SELECT 1;",
            "create function f() returns update strict language internal as 'f';",
            "COPY delete FROM stdin;",
            "SET CONSTRAINTS update DEFERRED;",
            "TRUNCATE update RESTART IDENTITY;",
            "ALTER TABLE t ADD COLUMN c update GENERATED ALWAYS AS (1) STORED;",
            "CREATE EVENT TRIGGER e ON create EXECUTE PROCEDURE f();",
            "ALTER TEXT SEARCH CONFIGURATION update ALTER MAPPING FOR word WITH ispell;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
        // Where the text doesn't parse as a whole, the keyword starts a statement as before.
        Tester::from("alter table t add column c\nupdate t set a = 1;")
            .expect_statements(vec!["alter table t add column c", "update t set a = 1;"]);
    }

    /// If the statement doesn't parse with the keyword, but a statement starting at the keyword
    /// does, a `;` is missing before it.
    #[test]
    fn statement_keyword_after_an_unfinished_statement() {
        // While typing, neither parses: the statement stays whole.
        Tester::from("select * from t where update = ")
            .assert_single_statement()
            .assert_no_errors();
        Tester::from("select * from t where\nupdate t set x = 1;")
            .expect_statements(vec!["select * from t where", "update t set x = 1;"])
            .assert_no_errors();
        Tester::from("select\ninsert into t values (1);")
            .expect_statements(vec!["select", "insert into t values (1);"])
            .assert_no_errors();
        // The same in a piece of the recovery pass on blank lines.
        Tester::from("select * from t where\nupdate t set x = 1\n\nvacuum")
            .expect_statements(vec![
                "select * from t where",
                "update t set x = 1",
                "vacuum",
            ])
            .assert_no_errors();
        Tester::from("select * from t where update = 1\n\nvacuum")
            .expect_statements(vec!["select * from t where update = 1", "vacuum"])
            .assert_no_errors();
    }

    /// Past the parses [`Splitter::statement_parses`] makes for one statement, a statement keyword
    /// after a statement that doesn't parse is held back, and [`crate::split`] decides where the
    /// statements start. Each `ALTER EXTENSION x UPDATE` ends in an `UPDATE` that can be a name,
    /// so the next `ALTER` is held back and the statement goes on. A cut in the first pass is
    /// final, and `UPDATE\nupdate pp set f1=f1+1;` parses. Found by the `splitter_vs_parser` fuzz
    /// target.
    #[test]
    fn statement_keyword_after_an_unfinished_statement_past_the_parses() {
        for statement in ["ALTER EXTENSION x UPDATE", "alter table a drop update"] {
            for lines in 1..=6 {
                let mut statements = vec![statement; lines];
                statements.push("update pp set f1=f1+1;");
                Tester::from(format!("\n{}", statements.join("\n")).as_str())
                    .expect_statements(statements);
            }
        }
    }

    /// Beyond the length [`Splitter::statement_parses`] parses, the statement is cut at the last
    /// keyword it holds back where the statement from there doesn't parse up to the keyword, see
    /// [`Splitter::cut_back`]: at the `ALTER` before the `UPDATE` of an `ALTER EXTENSION x UPDATE`
    /// line. A cut before the `UPDATE` left it on its own, or in the statement after it, which
    /// then parses as `UPDATE update pp SET ...`. The run of lines is one statement in the first
    /// pass up to about 330 lines.
    #[test]
    fn statement_keyword_after_an_unfinished_statement_beyond_the_length() {
        for statement in ["ALTER EXTENSION x UPDATE", "alter table a drop update"] {
            for lines in 320..=340 {
                let mut statements = vec![statement; lines];
                statements.push("update pp set f1=f1+1;");
                Tester::from(statements.join("\n").as_str()).expect_statements(statements);
            }
        }
    }

    /// Beyond the length [`Splitter::statement_parses`] parses, a statement keyword after a
    /// statement that parses starts a statement, though the statement from the last keyword it
    /// holds back, the column `update` after `order by`, doesn't parse up to it, see
    /// [`Splitter::cut_back`].
    #[test]
    fn statement_keyword_after_a_finished_statement_beyond_the_length() {
        let select = format!(
            "select {}a from t order by update nulls first",
            "a, ".repeat(3000)
        );
        for statement in [
            "update t set a = 1",
            "alter table t add c int",
            "delete from t",
            "select 1",
        ] {
            Tester::from(format!("{select}\n{statement}").as_str())
                .expect_statements(vec![&select, statement]);
        }
    }

    /// Past the parses of a statement over a blank line, the statement is cut at the last keyword
    /// it holds back as beyond the length, see [`Splitter::cut_back`]. The `x` before the blank
    /// line takes the parses, and the recovery pass splits the statement before the cut at the
    /// blank line.
    #[test]
    fn statement_keyword_after_an_unfinished_statement_over_a_blank_line_past_the_parses() {
        for statement in ["ALTER EXTENSION x UPDATE", "alter table a drop update"] {
            for lines in 1..=6 {
                let mut statements = vec!["x"];
                statements.extend(vec![statement; lines]);
                statements.push("update pp set f1=f1+1;");
                let input = format!("x\n\n{}", statements[1..].join("\n"));
                Tester::from(input.as_str()).expect_statements(statements);
            }
        }
    }

    /// A keyword after which a statement keyword continues the statement, like the `DO` of a
    /// rule's `DO SELECT`, can be a column label that ends a finished statement, like `do` in
    /// `select f do`. In a piece of the recovery pass that starts after the blank line in that
    /// statement, the start of the statement before the keyword doesn't parse, so the statement
    /// keyword after it is held back like one after an unfinished statement, and the piece is cut
    /// at it. So is one after `on`, which can be the value of an option of a `CREATE DATABASE`
    /// before the blank line. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keyword_after_a_label_in_a_piece_of_the_recovery() {
        Tester::from("%seleCT\nselect\n\nf do\nselect")
            .expect_statements(vec!["%", "seleCT", "select", "f do", "select"]);
        for (label, statement) in [
            ("do", "select 1"),
            ("also", "delete from t"),
            ("all", "select 1"),
            ("atomic", "select 1"),
            ("before", "update t set a = 1"),
            ("revoke", "select 1"),
        ] {
            let sql = format!("%select\nselect\n\nf {label}\n{statement}");
            Tester::from(sql.as_str()).expect_statements(vec![
                "%",
                "select",
                "select",
                &format!("f {label}"),
                statement,
            ]);
        }
        Tester::from("%select\ncreate\n\ndatabase d x on\nselect 1").expect_statements(vec![
            "%",
            "select",
            "create",
            "database d x on",
            "select 1",
        ]);
        // Where the statement before the keyword parses on its own, nothing changes.
        Tester::from("create rule r as on insert to t do also select 1;")
            .assert_single_statement()
            .assert_no_errors();
        Tester::from("insert into t values (1) on conflict do update set a = 1;")
            .assert_single_statement()
            .assert_no_errors();
    }

    /// A piece of the recovery pass after a blank line in a statement is read as the rest of the
    /// statement before the blank line, so a name or a type at its start isn't read as the start
    /// of a statement or an operand: the statement keyword after it starts a statement, as
    /// Postgres' grammar forces. Found by the grammar-rule sweep with the blank line before a
    /// sentence's last token.
    #[test]
    fn piece_after_a_blank_line_continues_the_statement_before_it() {
        for (before, after) in [
            ("select 1 as", "case"),
            ("select 1 as", "with"),
            ("select 1 as", "insert"),
            ("SELECT $1 AS", "UNION"),
            ("SELECT $1 AS", "FOR"),
            ("select a() over", "insert"),
            ("select distinct", "insert"),
            ("select from a as", "insert"),
            ("alter table a drop", "insert"),
            ("delete from a returning 1 as", "case"),
            ("create view a as select 1 as", "with"),
            ("CREATE POLICY a ON t FOR", "INSERT"),
        ] {
            let sql = format!("%select\n{before}\n\n{after}\nselect 1");
            Tester::from(sql.as_str())
                .expect_statements(vec!["%", "select", before, after, "select 1"]);
        }
        // The type `insert` of the `select` before the blank line, with `into a` its SELECT INTO.
        Tester::from("%select\nselect\n\n1::insert into a\nselect 1").expect_statements(vec![
            "%",
            "select",
            "select",
            "1::insert into a",
            "select 1",
        ]);
        // A rule's `DO ALSO SELECT` after the blank line stays whole: the statement after the
        // blank line starts at `create`, not at `b`, so `also` doesn't end it.
        Tester::from(
            "%select\nselect a from t order by\n\nb\ncreate rule r as on insert to t do also select 1",
        )
        .expect_statements(vec![
            "%",
            "select",
            "select a from t order by",
            "b",
            "create rule r as on insert to t do also select 1",
        ]);
        // Where the statement over the blank line doesn't parse, the piece is split on its own:
        // a `BEGIN ATOMIC` without its `END` doesn't hold the statements after the blank line.
        Tester::from("%select\ncreate function f() begin atomic\n\nselect 1;\nselect 2")
            .expect_statements(vec![
                "%",
                "select",
                "create function f() begin atomic",
                "select 1;",
                "select 2",
            ]);
    }

    /// A statement goes on over more than one blank line: a piece that doesn't finish the
    /// statement before the blank line, like `%` after `select ''`, leaves it open, and the piece
    /// after the next blank line is read as the rest of it, `select '' % insert g`. So the
    /// `select` after it starts a statement, as Postgres' grammar forces. Found by the
    /// `splitter_vs_parser` fuzz target, with `\r\r` as the blank lines.
    #[test]
    fn piece_after_blank_lines_continues_a_statement_left_open() {
        for blank_line in ["\n\n", "\r\r"] {
            let sql = format!("%select\nselect''{blank_line}%{blank_line}insert g\nselect");
            Tester::from(sql.as_str())
                .expect_statements(vec!["%", "select", "select''", "%", "insert g", "select"]);
        }
        Tester::from("%select\nselect 1 +\n\n2 +\n\n3\nselect 1").expect_statements(vec![
            "%",
            "select",
            "select 1 +",
            "2 +",
            "3",
            "select 1",
        ]);
        // A piece that finishes the statement leaves it open too: `case` is its column label.
        Tester::from("%select\nselect\n\n1\n\ncase\nselect 1")
            .expect_statements(vec!["%", "select", "select", "1", "case", "select 1"]);
        // Where the statement doesn't parse over the blank lines either, the last piece is split
        // on its own.
        Tester::from("%select\ncreate function f() begin atomic\n\n%\n\nselect 1;\nselect 2")
            .expect_statements(vec![
                "%",
                "select",
                "create function f() begin atomic",
                "%",
                "select 1;",
                "select 2",
            ]);
    }

    /// A blank line in a `(` that's never closed is no boundary of the recovery pass, but once
    /// the piece is cut at the `select` after the `;` in it, a statement can go on over it: here
    /// a SELECT INTO with the column `insert`, so the `select` after it starts a statement, as
    /// Postgres' grammar forces. A statement over a blank line that doesn't parse, `select e
    /// insensitive E`, is cut at it as before. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_over_a_blank_line_in_a_piece_cut_at_a_keyword() {
        Tester::from(
            "''with recursive e search (;select\nt\nselect\nt%\r\rs%insert into t\nselect\ne\r\r\
             insensitive\rE",
        )
        .expect_statements(vec![
            "''",
            "with recursive e search (;",
            "select\nt",
            "select\nt%\r\rs%insert into t",
            "select\ne",
            "insensitive\rE",
        ]);
    }

    /// A keyword that needs an operand elsewhere can be a column label that ends a finished
    /// statement, like `when` in `select d when`, so a statement keyword after it starts a
    /// statement, also before a blank line. The `SELECT` after it is the query of the `INSERT`, as
    /// in `insert into e`, a blank line and `SELECT` on their own. Where the keyword is an
    /// operand, like the column `insert` of the `SELECT INTO` after `and`, it stays one. Found by
    /// the fuzz target `splitter_vs_parser`.
    #[test]
    fn statement_keyword_after_a_label_that_ends_a_statement() {
        for label in [
            "when", "else", "not", "in", "is", "between", "distinct", "using", "join", "set", "by",
            "table",
        ] {
            Tester::from(format!("SELECT D {label} insert into e\n\nSELECT").as_str())
                .expect_statements(vec![
                    &format!("SELECT D {label}"),
                    "insert into e\n\nSELECT",
                ]);
        }
        Tester::from("insert into e\n\nSELECT").assert_single_statement();
        Tester::from("select d and insert into e;")
            .expect_statements(vec!["select d and insert into e;"])
            .assert_no_errors();
    }

    #[test]
    fn cte_after_terminated_create_stays_attached_to_insert() {
        Tester::from(
            "SELECT 1;\n\nWITH rand_value AS (SELECT string_agg(fipshash(i::text),'') AS val FROM generate_series(1,60) s(i))\nINSERT INTO brintest_3\nSELECT val, val, val, val FROM rand_value;\n\nSELECT 3;",
        )
        .expect_statements(vec![
            "SELECT 1;",
            "WITH rand_value AS (SELECT string_agg(fipshash(i::text),'') AS val FROM generate_series(1,60) s(i))\nINSERT INTO brintest_3\nSELECT val, val, val, val FROM rand_value;",
            "SELECT 3;",
        ])
        .assert_no_errors();
    }

    /// Each statement, followed by `SELECT 1;`, splits into itself and `SELECT 1;`, without errors.
    fn assert_splits_like_psql(statements: &[&str]) {
        for statement in statements {
            Tester::from(format!("{statement}\nSELECT 1;").as_str())
                .expect_statements(vec![statement, "SELECT 1;"])
                .assert_no_errors();
        }
    }

    #[test]
    fn create_schema_with_elements() {
        assert_splits_like_psql(&[
            "CREATE SCHEMA s CREATE TABLE t (a int);",
            "CREATE SCHEMA s\n  CREATE TABLE t (a int)\n  CREATE VIEW v AS SELECT * FROM t\n  CREATE INDEX ON t (a)\n  CREATE SEQUENCE q\n  CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();",
            "CREATE SCHEMA AUTHORIZATION r CREATE TABLE t (a int);",
        ]);
    }

    /// Postgres reads the elements after a blank line as part of the schema, even though each is
    /// a valid statement on its own.
    #[test]
    fn create_schema_with_elements_across_blank_lines() {
        let schema = "CREATE SCHEMA s\n  CREATE UNIQUE INDEX i ON t (a)\n\n  CREATE VIEW v AS\n    SELECT a + 1 AS a FROM t\n\n  CREATE TABLE t (\n    a serial\n  );";
        Tester::from(format!("{schema}\n\nSELECT 1;").as_str())
            .expect_statements(vec![schema, "SELECT 1;"])
            .assert_no_errors();
    }

    /// A `CREATE SCHEMA` without elements before the blank line is missing its `;`.
    #[test]
    fn create_schema_without_elements_before_blank_line() {
        Tester::from("CREATE SCHEMA s\n\nCREATE TABLE t (a int);")
            .expect_statements(vec!["CREATE SCHEMA s", "CREATE TABLE t (a int);"]);
    }

    /// Only a table, index, sequence, trigger or view is an element of a schema; any other
    /// `CREATE` after a `CREATE SCHEMA` starts a statement.
    #[test]
    fn create_schema_before_create_that_is_no_element() {
        Tester::from("CREATE SCHEMA A\nCREATE SCHEMA A")
            .expect_statements(vec!["CREATE SCHEMA A", "CREATE SCHEMA A"]);
        Tester::from("CREATE SCHEMA s CREATE OR REPLACE FUNCTION f() RETURNS int RETURN 1;")
            .expect_statements(vec![
                "CREATE SCHEMA s",
                "CREATE OR REPLACE FUNCTION f() RETURNS int RETURN 1;",
            ]);
        assert_splits_like_psql(&[
            "CREATE SCHEMA s CREATE LOCAL TEMP TABLE t (a int) CREATE UNLOGGED SEQUENCE q;",
            "CREATE SCHEMA s CREATE OR REPLACE RECURSIVE VIEW v (a) AS SELECT 1 CREATE CONSTRAINT TRIGGER tr AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();",
        ]);
    }

    /// `CREATE TABLE ... AS` is no element of a schema, unlike `CREATE TABLE t (...)`, `OF` and
    /// `PARTITION OF`.
    #[test]
    fn create_schema_before_create_table_as() {
        Tester::from("CREATE SCHEMA I CREATE TABLE c AS select")
            .expect_statements(vec!["CREATE SCHEMA I", "CREATE TABLE c AS select"]);
        for (schema, table) in [
            (
                "CREATE SCHEMA AUTHORIZATION r",
                "CREATE TABLE schema_not_existing.view AS SELECT 1;",
            ),
            ("CREATE SCHEMA s", "CREATE UNLOGGED TABLE t AS SELECT 1;"),
            (
                "CREATE SCHEMA s",
                "CREATE TEMP TABLE IF NOT EXISTS c.s.t (a, b) WITH (fillfactor = 70) AS SELECT 1, 2;",
            ),
        ] {
            Tester::from(format!("{schema}\n  {table}").as_str())
                .expect_statements(vec![schema, table]);
        }
        assert_splits_like_psql(&[
            "CREATE SCHEMA s CREATE TABLE t (a int);",
            "CREATE SCHEMA s CREATE TABLE IF NOT EXISTS s.t () CREATE TABLE u OF typ;",
            "CREATE SCHEMA s CREATE TABLE t PARTITION OF p DEFAULT;",
        ]);
    }

    #[test]
    fn with_that_starts_no_cte() {
        assert_splits_like_psql(&[
            "COPY t TO stdout WITH (FORMAT csv);",
            "COPY t TO stdout WITH CSV HEADER;",
            "DECLARE c CURSOR WITH HOLD FOR SELECT 1;",
            "DECLARE c CURSOR FOR SELECT * FROM t FETCH FIRST 2 ROWS WITH TIES;",
            "DROP DATABASE d WITH (FORCE);",
            "REFRESH MATERIALIZED VIEW m WITH NO DATA;",
            "SELECT js IS JSON WITH UNIQUE KEYS FROM t;",
            "CREATE CAST (int4 AS t) WITH INOUT AS IMPLICIT;",
            "CREATE ROLE r WITH LOGIN PASSWORD 'x';",
        ]);
        Tester::from("COPY t FROM stdin WITH DELIMITER AS '|';\n1|2\n\\.\nSELECT 1;")
            .expect_statements(vec![
                "COPY t FROM stdin WITH DELIMITER AS '|';",
                "SELECT 1;",
            ])
            .assert_no_errors();
    }

    #[test]
    fn cte_search_and_cycle() {
        let cte = "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t)";
        assert_splits_like_psql(&[
            &format!("{cte} SEARCH DEPTH FIRST BY n SET seq\nSELECT * FROM t;"),
            &format!("{cte} SEARCH BREADTH FIRST BY n SET seq SELECT * FROM t;"),
            &format!("{cte} CYCLE n SET is_cycle USING path\nSELECT * FROM t;"),
            &format!(
                "{cte} CYCLE n SET is_cycle TO true DEFAULT false USING path SELECT * FROM t;"
            ),
            &format!(
                "{cte} SEARCH DEPTH FIRST BY n SET seq CYCLE n SET is_cycle USING path\nSELECT * FROM t;"
            ),
            &format!("EXPLAIN (COSTS OFF) {cte} SEARCH DEPTH FIRST BY n SET seq\nSELECT * FROM t;"),
            &format!("CREATE VIEW v AS {cte} SEARCH DEPTH FIRST BY n SET seq\nSELECT * FROM t;"),
        ]);
    }

    /// The query after CTEs can be in parentheses, so a statement keyword after its `)` starts a
    /// statement, also where the CTEs are in a statement that takes a query, e.g. a view, which
    /// took the statement after it. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_after_a_cte_query_in_parentheses() {
        let cte = "with recursive t(n) as (select 1 union all select n + 1 from t)";
        for first in [
            "create view v as with c as (select 1) (select 1)".to_string(),
            format!("create view v as {cte} search depth first by n set s (select * from t)"),
            format!("create view v as {cte} cycle n set c using p (select * from t)"),
            format!(
                "create view v as {cte} search depth first by n set s cycle n set c using p \
                 (select * from t)"
            ),
            format!("prepare p as {cte} (select * from t)"),
            format!("insert into x {cte} (select * from t)"),
            format!("{cte} search depth first by n set s (select * from t)"),
            format!("{cte} cycle n set c using p (select * from t)"),
            format!("explain {cte} (select * from t)"),
        ] {
            Tester::from(format!("{first}\nselect 1;").as_str())
                .expect_statements(vec![first.as_str(), "select 1;"])
                .assert_no_errors();
        }
        // The query of a CTE is in parentheses after `AS [[NOT] MATERIALIZED]`.
        for sql in [
            "create view v as with c as (select 1) select * from c;",
            "prepare p as with c as materialized (select 1) select * from c;",
            "create view v as with c as not materialized ((select 1))\nselect * from c;",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
    }

    #[test]
    fn intersect_and_distinct_before_select() {
        assert_splits_like_psql(&[
            "SELECT a FROM t INTERSECT\nSELECT a FROM u;",
            "SELECT a FROM t INTERSECT ALL SELECT a FROM u;",
            "(SELECT 1 UNION SELECT 2) INTERSECT\nSELECT 2;",
            "SELECT 1 UNION DISTINCT SELECT 2;",
            "select intersect select;",
        ]);
    }

    /// A statement after a finished `ALTER` or `INSERT` without a `;` starts at its keyword, while
    /// a clause of `ALTER` or the query of `INSERT` continues it.
    #[test]
    fn statements_after_an_alter_or_insert_without_semicolon() {
        for (first, next) in [
            (
                "alter table a add column x int",
                "alter table b add column y int",
            ),
            (
                "alter domain dom set not null",
                "alter table t add column b int",
            ),
            ("ALTER POLICY p2 ON s2", "alter table t add column b int"),
            (
                "alter table a add column x int",
                "alter index i rename to j",
            ),
            (
                "alter table a add column x int",
                "with x as (select 1) select * from x",
            ),
            ("INSERT INTO t DEFAULT VALUES", "select a from t"),
            ("insert into t select 1", "select a from t"),
            (
                "insert into t values (1)",
                "with x as (select 1) select * from x",
            ),
            ("insert into t (select 1)", "select a from t"),
            ("insert into t ((select 1))", "insert into t values (1)"),
            (
                "insert into t (values (1))",
                "with x as (select 1) select * from x",
            ),
            (
                "insert into t (a) (with x as (select 1) select * from x)",
                "select a from t",
            ),
        ] {
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
        assert_splits_like_psql(&[
            "ALTER TABLE t ALTER type TYPE text, ALTER index SET NOT NULL;",
            "ALTER ROLE r WITH LOGIN;",
            "INSERT INTO t WITH x AS (SELECT 1) SELECT * FROM x;",
            "INSERT INTO t (a) SELECT 1 UNION ALL\nSELECT 2;",
            "INSERT INTO t (SELECT 1)\nUNION SELECT 2;",
            "INSERT INTO t (values)\nSELECT 1;",
        ]);
        // At the end of the text, a name after `WITH` ends the `ALTER` rather than a CTE.
        for sql in [
            "ALTER ROLE r WITH LOGIN",
            "ALTER TEXT SEARCH CONFIGURATION c ALTER MAPPING FOR word WITH simple",
        ] {
            Tester::from(sql).assert_single_statement();
        }
    }

    /// `ON`, `ALL`, `DISTINCT`, `KEY`, `SHARE`, `OF` and `OR` continue a statement with a statement keyword
    /// only as the event of a rule, a foreign key or a trigger, in a set operation and in a lock.
    /// Elsewhere they end it, as does any token after which a statement keyword continues the
    /// statement, like `ALSO` or `AFTER`, where it's a name that ends a finished statement.
    #[test]
    fn statement_keywords_after_tokens_that_end_statements() {
        for (first, next) in [
            ("set geqo = on", "select a from t"),
            ("set geqo = on", "update t set a = 1"),
            ("set geqo to on", "insert into t values (1)"),
            ("CLOSE ALL", "select a from t"),
            ("DISCARD ALL", "select a from t"),
            ("alter function f(int) reset all", "select a from t"),
            ("select a from t group by key", "update t set a = 1"),
            ("select a from t group by key", "insert into t values (1)"),
            ("select * from t for share", "update t set a = 1"),
            ("create index i on t (a) nulls distinct", "select a from t"),
            ("alter table t not of", "delete from t where a = 1"),
            ("select a or", "update t set a = 1"),
            // Names that end a finished statement.
            ("move also", "select a from t"),
            ("move instead", "insert into t values (1)"),
            ("lock atomic", "select a from t"),
            ("select x do", "delete from t where a = 1"),
            ("select x then", "update t set a = 1"),
            ("analyze x.on", "select a from t"),
            (
                "select a from audit order by after",
                "insert into t values (1)",
            ),
            ("select x.grant", "create table t (a int)"),
            ("select 1 as on", "select a from t"),
            ("set search_path = a, on", "update t set a = 1"),
            ("alter database d x on", "select a from t"),
            (
                "create database d with owner r x on",
                "insert into t values (1)",
            ),
            (
                "alter text search configuration c add mapping for word with recursive",
                "select a from t",
            ),
        ] {
            Tester::from(format!("{first}\n{next}").as_str())
                .expect_statements(vec![first, next])
                .assert_no_errors();
        }
        assert_splits_like_psql(&[
            "CREATE RULE r AS ON SELECT TO t DO INSTEAD SELECT 1;",
            "CREATE TABLE t (a int REFERENCES u ON UPDATE CASCADE ON DELETE SET NULL);",
            "SELECT 1 UNION ALL\nSELECT 2;",
            "SELECT * FROM t FOR NO KEY UPDATE;",
            "LOCK t IN SHARE UPDATE EXCLUSIVE MODE;",
            "CREATE TRIGGER tr INSTEAD OF INSERT OR UPDATE ON v FOR EACH ROW EXECUTE FUNCTION f();",
            "CREATE TRIGGER tr BEFORE INSERT OR UPDATE OF c OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION f();",
        ]);
    }

    /// A statement keyword after the `ALL` or `DISTINCT` of a set operation continues the
    /// statement without a parse, so the statement's parses are left for the keyword after a
    /// finished one. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn statement_keyword_after_set_operations() {
        for first in [
            "SELECT UNION SELECT UNION SELECT UNION SELECT UNION SELECT ALL",
            "SELECT UNION ALL SELECT UNION ALL SELECT UNION ALL SELECT UNION ALL SELECT ALL",
            "SELECT 1 INTERSECT DISTINCT SELECT 2 EXCEPT ALL SELECT 3 UNION DISTINCT SELECT 4 \
             UNION ALL SELECT x.union all",
        ] {
            Tester::from(format!("{first} SELECT").as_str())
                .expect_statements(vec![first, "SELECT"])
                .assert_no_errors();
        }
    }

    /// `BEGIN` before a statement keyword is a transaction that misses its `;`.
    #[test]
    fn begin_without_semicolon() {
        for next in ["select a from t", "alter table t add column b int"] {
            Tester::from(format!("BEGIN\n{next}").as_str())
                .expect_statements(vec!["BEGIN", next])
                .assert_no_errors();
        }
    }

    /// Outside `BEGIN ATOMIC`, `begin` is a name, so it opens no block up to an `END`.
    #[test]
    fn begin_as_a_name() {
        Tester::from("SELECT begin i SELECT").expect_statements(vec!["SELECT begin i", "SELECT"]);
        Tester::from("SELECT begin FROM t;\nSELECT 1;")
            .expect_statements(vec!["SELECT begin FROM t;", "SELECT 1;"])
            .assert_no_errors();
    }

    /// Outside `CREATE [OR REPLACE] FUNCTION | PROCEDURE`, `begin atomic` are names too, e.g. the
    /// column `begin` and its label `atomic`, so they open no block up to an `END`. Found by the
    /// name places of `tests/grammar_rules.rs`.
    #[test]
    fn begin_atomic_outside_a_routine() {
        for first in [
            "select begin atomic",
            "select distinct begin atomic",
            "select 1::begin atomic",
        ] {
            Tester::from(format!("{first}\nselect 1").as_str())
                .expect_statements(vec![first, "select 1"])
                .assert_no_errors();
        }
        for sql in [
            "create or replace procedure p() begin atomic select 1; end",
            "create function f() returns int begin atomic select 1;\nselect 2; end",
        ] {
            Tester::from(sql)
                .expect_statements(vec![sql])
                .assert_no_errors();
        }
    }

    #[test]
    fn on_commit_delete_rows() {
        assert_splits_like_psql(&[
            "CREATE TEMP TABLE t (a int) ON COMMIT DELETE ROWS;",
            "CREATE TEMP TABLE t ON COMMIT DELETE ROWS AS SELECT 1;",
        ]);
    }

    #[test]
    fn lock_share_update_exclusive() {
        assert_splits_like_psql(&["LOCK TABLE t IN SHARE UPDATE EXCLUSIVE MODE;"]);
    }

    #[test]
    fn queries_of_prepare_declare_and_rules() {
        assert_splits_like_psql(&[
            "PREPARE p AS UPDATE t SET a = $1;",
            "PREPARE p (int) AS\n  INSERT INTO t SELECT $1;",
            "PREPARE p AS DELETE FROM t;",
            "PREPARE p AS WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x;",
            "DECLARE c CURSOR FOR WITH x AS (SELECT 1) SELECT * FROM x;",
            "create rule r as on insert to t do also\n  insert into u (a)\n  select new.a;",
            "create rule r as on insert to t do select new.a;",
            "CREATE RULE r AS ON UPDATE TO x DO INSTEAD WITH t AS (SELECT OLD.*)\n  UPDATE y SET a = t.n FROM t;",
            "CREATE RULE r AS ON INSERT TO x DO INSTEAD WITH t AS (INSERT INTO y DEFAULT VALUES RETURNING *)\n  INSERT INTO z SELECT * FROM t;",
        ]);
    }

    /// The fixes above must not keep half-written SQL from splitting.
    #[test]
    fn half_written_with() {
        Tester::from("SELECT 1\nWITH x AS (SELECT 2) SELECT * FROM x;")
            .expect_statements(vec!["SELECT 1", "WITH x AS (SELECT 2) SELECT * FROM x;"]);
        Tester::from("COPY t TO stdout WITH\nSELECT 1;")
            .expect_statements(vec!["COPY t TO stdout WITH", "SELECT 1;"]);
        // Without the `(`, the CTE doesn't run to the next `)`.
        Tester::from("WITH x AS SELECT 1;\nSELECT (2);")
            .expect_statements(vec!["WITH x AS SELECT 1;", "SELECT (2);"]);
    }

    #[test]
    fn with_at_the_end_does_not_panic() {
        for (sql, last) in [
            ("with", "with"),
            ("select 1;\nwith", "with"),
            ("''with", "with"),
            ("with recursive", "with recursive"),
        ] {
            let ranges = split(sql).ranges;
            assert_eq!(ranges.last().map(|range| &sql[*range]), Some(last), "{sql}");
        }
    }

    #[test]
    fn empty_input() {
        assert_eq!(split("").ranges.len(), 0);
        assert_eq!(split("   \n  \n ").ranges.len(), 0);
    }

    /// A small deterministic random number generator (xorshift), so that a failure reproduces.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    /// Statements of the kinds the splitter treats differently.
    const STATEMENTS: &[&str] = &[
        "create table t (id bigint primary key, name text not null);",
        "create index t_name_idx on t (name);",
        "create function f(a int) returns int language sql as $$ select a + 1 $$;",
        "create function g(a int) returns int language sql begin atomic select a; select a + 1; end;",
        "select c.relname from pg_class c where c.relnatts = 1 order by 1;",
        "insert into t (id, name) values (1, 'x') on conflict (id) do update set name = 'y';",
        "update t set name = 'z' where id = 1",
        "delete from t where id in (select id from t)",
        "with x as (select 1) select * from x;",
        "-- a comment\nselect 1;",
        "/* a block\ncomment */ select 2;",
        "select 'a;b', \"c;d\";",
        "alter table t add column c int;",
        "begin;",
        "commit;",
        "select 1\n\nfrom t;",
        "selec 1;",
        "grant select on t to public;",
        "select 1 as x \\gset\n",
        "\\set x 1 \\\\ select :x;",
        "\\if :x\n",
        "copy t from stdin;\n1\tx\n\\N\tselect 1;\n\\.\n",
        "copy t from stdin; /* a\nb */ select 1\n1\tx\n\\.\n",
        "copy t from stdin;\nselect 1;\n\\.\n",
    ];

    /// Text inserted by the edits: whole statements, and fragments that can merge, cut or quote
    /// statements.
    const SNIPPETS: &[&str] = &[
        ";",
        "\n",
        "\n\n",
        " ",
        "x",
        "select 1",
        "select",
        "from t",
        "begin atomic",
        "end;",
        "(",
        ")",
        "'",
        "$$",
        "/*",
        "*/",
        "--",
        ",",
        "with",
        "delete",
        "create table q (a int);",
        "\\d t\n",
        "\\gset",
        "\\\\",
        "`",
        "\\echo don't\n",
        "copy t from stdin;\n",
        "stdin",
        "é",
        "insert into",
        "case when true then 1 end",
    ];

    /// `statements` random statements of [`STATEMENTS`]. Without `meta_commands`, none is a psql
    /// meta-command, which ends the statement before it for the lexer too, parentheses and all:
    /// then a `(` typed above a COPY can hide its data.
    fn document(rng: &mut Rng, statements: usize, meta_commands: bool) -> String {
        let mut sql = String::new();
        let mut added = 0;
        while added < statements {
            let statement = STATEMENTS[rng.below(STATEMENTS.len())];
            if !meta_commands && statement.contains('\\') && !statement.starts_with("copy") {
                continue;
            }
            added += 1;
            sql.push_str(statement);
            sql.push_str(["\n", "\n\n", " "][rng.below(3)]);
        }
        sql
    }

    fn char_boundary(sql: &str, mut offset: usize) -> usize {
        while !sql.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn edit(rng: &mut Rng, sql: &str) -> String {
        let at = char_boundary(sql, rng.below(sql.len() + 1));
        let end = char_boundary(sql, (at + rng.below(40)).min(sql.len()));
        let inserted = match rng.below(4) {
            0 => "",
            1 => STATEMENTS[rng.below(STATEMENTS.len())],
            _ => SNIPPETS[rng.below(SNIPPETS.len())],
        };
        let end = if inserted.is_empty() || rng.below(2) == 0 {
            end
        } else {
            at
        };
        format!("{}{inserted}{}", &sql[..at], &sql[end..])
    }

    /// A line break added to or removed from a meta-command moves text between it and the SQL
    /// around it without touching a `\`; the region around the change covers it.
    #[test]
    fn split_edited_around_meta_commands() {
        let old = "select 1;\nselect 2;\nselect 3;\n\\echo a b\nselect 4;\nselect 5;\nselect 6;\n";
        let previous = split(old);
        for new in [
            old.replace("a b", "a\nb"),
            old.replace("a b\n", "a b"),
            old.replace("\n\\echo", "\\echo"),
            old.replace("select 2;", "select 2 \\gset"),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new}");
        }
    }

    /// COPY data can start after a statement before the region, so a region that holds some is
    /// split with the whole file.
    #[test]
    fn split_edited_around_copy_data() {
        let old = "select 0;\ncopy t from stdin; select 1; select 2;\nfoo bar\n\\.\nselect 3;\nselect 4;\nselect 5;\nselect 6;\n";
        let previous = split(old);
        for new in [
            old.replace("select 3", "select 33"),
            old.replace("foo", "fooo"),
            old.replace("stdin", "stdon"),
            old.replace("select 0", "copy u from stdin"),
            old.replace("select 6;", "copy u from stdin;\nselect 6;"),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new}");
        }

        // The first word of a statement is its first identifier, so `%copy t from stdin;` is a
        // COPY statement too. Deleting the `(` before it, which kept its `;` from ending the
        // statement, starts the COPY data.
        let old = "select 1;\nselect 1;\nupdate t set x = 1\n\n(select 2;%copy t from stdin;\n1\n\\.\nselect 1;\nselect 1;\n";
        let previous = split(old);
        for new in [
            old.replace("update t set x = 1\n\n(", ""),
            old.replace("(select 2;", "select 2;"),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new}");
        }

        // A change after the `\.` of a line can make it the end of the data of a COPY statement
        // before the region, or stop it from being one, without touching the `\`.
        let old = "copy t from stdin;\nselect 1;\nselect 2;\nselect 3;\nselect 4;\nselect 5;\n\\.x\nselect 6;\n";
        for (old, new) in [
            (old.to_owned(), old.replace("\\.x", "\\.")),
            (old.replace("\\.x", "\\."), old.to_owned()),
            (old.replace("x\n", ""), old.replace("x\n", "\n")),
            (old.replace("x\n", "\n"), old.replace("x\n", "")),
        ] {
            let previous = split(&old);
            assert_eq!(split_edited(&old, &previous, &new), split(&new), "{new}");
        }
    }

    /// After `create function begin()`, psql's statement goes on to the end of the text, so the
    /// lexer is fresh at none of the statements after it, and the COPY after them has no data.
    /// A region that starts at one of them would read some.
    #[test]
    fn split_edited_in_a_begin_block_with_copy_data() {
        let old = "copy a from stdin;\n1\n\\.\ncreate function begin() returns int return 1;\n\
                   select 1;\nselect 2;\ncopy t from stdin;\nselect 3;\n\\.\nselect 4;\nselect 5;\n\
                   select 6;\n";
        let previous = split(old);
        assert_eq!(previous.copy_data.len(), 1);
        for new in [
            old.replace("select 3", "select 33"),
            old.replace("begin()", "f()"),
            old.replace("select 1;", "select (1;"),
            old.replace("select 6;", "create function f() begin atomic select 6;"),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new}");
        }
    }

    /// The errors of a statement can depend on the statements before the region even where its
    /// range doesn't: `with x` is an incomplete WITH after `-select a comment`, but not after
    /// `select a comment`, where the region starts.
    #[test]
    fn split_edited_keeps_the_errors_of_the_context() {
        let old = "select 1;\n-select a comment with x\n";
        let previous = split(old);
        let new = format!("{old}\n");
        assert_eq!(split_edited(old, &previous, &new), split(&new));
    }

    /// The statements after the region can be cut out of a range of the first pass that starts
    /// in the region, and get their errors from all of it: `with x` is an incomplete WITH in
    /// `select select- a comment with x`, but not on its own.
    #[test]
    fn split_edited_keeps_ranges_of_the_first_pass_whole() {
        for (old, new) in [
            (
                "-- a comment\nselect select- a comment with x\n",
                "-- a calter table t add column c text;\nnt with x\nselect select- a comment with x\n",
            ),
            (
                "select * from t;\r\nselect select- a comment with x\n",
                "select * from t;\r)select select- a comment with x\n",
            ),
        ] {
            let previous = split(old);
            assert_eq!(split_edited(old, &previous, new), split(new), "{new}");
        }
    }

    /// The first pass of the region looks past its end: `with` at the end of the text starts a
    /// CTE, so it cuts `with` off `select-select with`, which the whole text keeps in one range
    /// before `alter table`. `with` is cut out of that range by the recovery.
    #[test]
    fn split_edited_keeps_the_ranges_of_the_first_pass_at_the_end_of_the_region() {
        let old = "-select\nwith s()select-select with\nalter table";
        let new = "-select\nwith\rs()select-select with\nalter table";
        let previous = split(old);
        assert_eq!(split_edited(old, &previous, new), split(new));
    }

    /// Whether a `(` is closed depends on all the text after it, so a `)` that closes the
    /// unclosed `(` of the INSERT from a statement after the region splits the whole file. Other
    /// changes around it split only the region, a `)` in the INSERT itself included.
    #[test]
    fn split_edited_around_an_unclosed_parenthesis() {
        let old = "select 1;\n\nselect 2;\n\nselect 3;\n\ninsert into t (id, name) values (1,\n\n\
                   select 4;\n\nselect 5;\n\nselect 6;\n\nselect 7 from t;\n\nselect 8;\n";
        let previous = split(old);
        for (new, incremental) in [
            (old.replace("from t", "from tx"), true),
            (old.replace("from t", "from t()"), true),
            (old.replace("values (1,", "values (1, 2"), true),
            (old.replace("select 1;", "select (1;"), true),
            (old.replace("select 2;", "select 2 values (;"), true),
            (old.replace("values (1,", "values (1)"), true),
            (old.replace("from t", "from t)"), false),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new}");
            assert_eq!(
                split_region(old, &previous, &new).is_some(),
                incremental,
                "{new:?}"
            );
        }
    }

    /// Like psql, the lexer reads no COPY data after a `(` that's never closed, even where the
    /// splitter ends the statement of the `(` at a blank line, see [`Splitter::parenthesis`]. So
    /// typing one above COPY data turns it into statements, and `split_edited` splits all of the
    /// text, though the statements before the COPY don't change.
    #[test]
    fn no_copy_data_after_an_unclosed_parenthesis() {
        let old = "select é, 😀 from t\rwhere x = 1;\rselect 1;\nupdate t set x = 1\n\nselect 2;\n\
                   update t set x = 1\n\nselect 2;\nselect 1;\ncopy t from stdin;\n1\n\\.\n";
        let new = old.replacen("update", "(pdate", 1);
        Tester::from(new.as_str()).expect_statements(vec![
            "select é, 😀 from t\rwhere x = 1;",
            "select 1;",
            "(pdate t set x = 1",
            "select 2;",
            "update t set x = 1",
            "select 2;",
            "select 1;",
            "copy t from stdin;",
            "1",
        ]);
        let previous = split(old);
        assert_eq!(previous.copy_data.len(), 1);
        assert_eq!(split_edited(old, &previous, &new), split(&new));

        // The same with the `(` of the first statement, whose `)` an edit deletes. The `${...}`
        // of a migration tool's placeholders, as written, hold no parenthesis.
        let old = "insert into t values (${A}, ${B:-x});\nselect 1;\nselect x from t where y = 'é😀';\r\n\
                   select 1;\nselect 1;\ncreate function f() returns int language sql as $$ select 1; select 2 $$;\n\
                   copy t from stdin;\n1\n\\.\n";
        let new = old.replacen("});", "update t set x = 1\n\nselect 2;\n;", 1);
        let previous = split(old);
        assert_eq!(previous.copy_data.len(), 1);
        let expected = split(&new);
        assert!(expected.copy_data.is_empty());
        assert_eq!(
            expected.paren_signatures.first(),
            Some(&ParenSignature { close: 0, open: 1 })
        );
        assert_eq!(split_edited(old, &previous, &new), expected);

        // The same with a `(` and a blank line typed at the start of the text. Found by the
        // `split_edited` search of the Nightly of 2026-12-13, before #1775.
        let old = "create;a;copy from stdin;\n\\.";
        let new = format!("(\n\n{old}");
        let previous = split(old);
        assert_eq!(split_edited(old, &previous, &new), split(&new));
    }

    /// The parentheses typed above COPY data that keep it data: a `)` that closes no `(`, and a
    /// `(` that a meta-command after it closes for the lexer. [`split_edited`] splits only the
    /// statements around them.
    #[test]
    fn split_edited_above_copy_data_that_stays_data() {
        let old = "select 1;\n\nselect 2;\n\nupdate t set x = 1 where y = 2;\n\nselect 3;\n\\set x 1\n\
                   select 4;\n\nselect 5;\ncopy t from stdin;\n1\n\\.\nselect 6;\n";
        let previous = split(old);
        assert_eq!(previous.copy_data.len(), 1);
        for new in [
            old.replacen("where", ")where", 1),
            old.replacen("where", "(where", 1),
        ] {
            let expected = split(&new);
            assert_eq!(expected.copy_data.len(), 1, "{new}");
            assert_eq!(
                split_region(old, &previous, &new).as_ref(),
                Some(&expected),
                "{new}"
            );
        }
    }

    /// Parentheses typed above COPY data, which the lexer reads only after a COPY outside
    /// parentheses. [`split_edited_is_split`] rarely gets there: its meta-commands end a
    /// statement for the lexer, parentheses and all, and its other edits pile up parentheses
    /// that close a typed `(` or hide the COPY data before it's typed. Here a meta-command closes
    /// the parentheses before it for the lexer.
    #[test]
    fn split_edited_above_copy_data_is_split() {
        const PARTS: &[&str] = &[
            "select 1;",
            "update t set x = 1",
            "insert into t (id) values (1);",
            "select f(1,\n\n2);",
            "copy t from stdin;\n1\tx\n\\.\n",
            "\\set x 1\n",
            // psql reads on after the data, so the second COPY is none, and the `\.` is in a string.
            "copy t from stdin; select 1\n1\tx\n\\.\ncopy t from stdin begin atomic;\n\nselect f('\n\\.\n'); end;",
        ];
        const TYPED: &[&str] = &["(", ")", "\n\n", "select 2;", ";", "x", ""];
        let seed =
            std::env::var("SPLIT_SEED").map_or(0x2545_f491_4f6c_dd1d, |seed| seed.parse().unwrap());
        let mut rng = Rng(seed);
        let mut incremental_edits = 0;
        for document_index in 0..20 {
            let mut sql = String::new();
            for _ in 0..30 {
                sql.push_str(PARTS[rng.below(PARTS.len())]);
                sql.push_str(["\n", "\n\n"][rng.below(2)]);
            }
            let mut previous = split(&sql);
            for _ in 0..50 {
                let at = char_boundary(&sql, rng.below(sql.len() + 1));
                let end = char_boundary(&sql, (at + rng.below(2)).min(sql.len()));
                let new = format!(
                    "{}{}{}",
                    &sql[..at],
                    TYPED[rng.below(TYPED.len())],
                    &sql[end..]
                );
                let expected = split(&new);
                let edited = split_edited(&sql, &previous, &new);
                assert_eq!(
                    edited, expected,
                    "document {document_index}, from\n{sql:?}\nto\n{new:?}"
                );
                incremental_edits += usize::from(split_region(&sql, &previous, &new).is_some());
                sql = new;
                previous = edited;
            }
        }
        println!("{incremental_edits} of 1000 edits split incrementally");
    }

    /// A `;` typed below a `copy t from stdin` without one ends it for the lexer, and the lines
    /// after it up to the `\.` become its data, though the COPY is before the region.
    #[test]
    fn split_edited_ends_an_open_copy() {
        let old = "copy t from stdin\nselect 1\nselect 2\nselect 3\nselect 4\nselect 5\n\
                   select 6\nselect 7\n\\.\nselect 8;\n";
        let previous = split(old);
        for new in [
            old.replace("select 4\n", "select 4;\n"),
            old.replace("select 1\n", "select 1;\n"),
            old.replace("select 7\n", "select 7;\n"),
        ] {
            let expected = split(&new);
            assert!(!expected.copy_data.is_empty(), "{new:?}");
            assert_eq!(split_edited(old, &previous, &new), expected, "{new:?}");
        }
    }

    /// A line that is `\.` is a meta-command unless it ends the COPY data of a COPY statement
    /// before it, so `copy` → `opy` far above it makes it one, and the statement after it, the
    /// last of the region, follows a meta-command. The edits of the `pgls_workspace` proptest
    /// seed `cc f8a4def6`, one after the other.
    #[test]
    fn split_edited_breaking_a_copy_above_its_end() {
        let function =
            "create function f() returns int language sql as $$ select 1; select 2 $$;\n";
        let mut sql = format!(
            "select 1;\nselect 1;\n{}copy t from stdin;\n1\n\\.\nselect 1;\n",
            function.repeat(3)
        );
        let mut previous = split(&sql);
        for new in [
            sql.replace("stdin;\n1\n", &format!("stdin;{function}\n")),
            format!(
                "select 1;\nselect 1;\n{}copy t from stdin;{function}\n\\.\nselect select 1;\n;\n",
                function.repeat(3)
            ),
            format!(
                "select 1;\nselect 1;\n{function}opy t from stdin;{function}\n\\.\nselect select 1;\n;\n"
            ),
        ] {
            let edited = split_edited(&sql, &previous, &new);
            assert_eq!(edited, split(&new), "from\n{sql}\nto\n{new}");
            sql = new;
            previous = edited;
        }
    }

    /// The region can hold COPY statements and their data, and start or end next to them: it
    /// starts where the lexer is fresh, and the lexer leaves it in the same state as before.
    #[test]
    fn split_edited_around_copy_statements() {
        let old = "create table t (id int, name text);\n\nalter table t owner to postgres;\n\n\
                   copy t (id, name) from stdin;\n1\tone\n2\ttwo\n\\.\n\n\
                   copy u (id) from stdin;\n1\n\\.\n\n\
                   alter table only t add constraint t_pkey primary key (id);\n\n\
                   create index t_name_idx on t using btree (name);\n\n\
                   copy v from stdin;\n\nselect 1;\n\nselect 2;\n";
        let previous = split(old);
        for new in [
            old.replace("2\ttwo\n", "2\ttwo\n3\tthree\n"),
            old.replace("2\ttwo", "2\ttwi"),
            old.replace("(id, name) from", "(id, name, note) from"),
            old.replace(
                "alter table t owner",
                "alter table t owner to x;\n\nalter table t owner",
            ),
            old.replace("alter table only t", "select 3;\n\nalter table only t"),
            old.replace("using btree", "using hash"),
            old.replace("select 1;", "select 11;"),
            old.replace("copy u (id)", "copy u (id, x)"),
            // A COPY without data, as in Postgres' regression files: no line after it is `\.`.
            old.replace("select 1;", "select (1;"),
            old.replace("copy v from stdin;", "copy v from stdin; select 0;"),
        ] {
            let expected = split(&new);
            assert_eq!(
                split_region(old, &previous, &new).as_ref(),
                Some(&expected),
                "{new:?}"
            );
        }
        // These change the COPY data of the statement before, or turn a COPY into one, so all
        // of the text is split.
        for new in [
            old.replace(
                "copy t (id, name) from stdin;",
                "copy t (id, name) from stdin",
            ),
            old.replace("2\ttwo\n\\.", "2\ttwo\n\\x"),
            old.replace("select 1;", "copy w from stdin;"),
        ] {
            assert_eq!(split_edited(old, &previous, &new), split(&new), "{new:?}");
        }
    }

    /// A `(` typed above COPY data hides it, but not across a meta-command between them, which
    /// ends the statement for the lexer, parentheses and all, unless it's COPY data itself.
    #[test]
    fn split_edited_parenthesis_above_a_meta_command() {
        let old = "select 1;\n\nselect 2;\n\nupdate t set x = 1 where y = 2;\n\nselect 3;\n\n\
                   select 4;\n\nselect 5;\n\\set x 1\ncopy t from stdin;\n1\n\\.\nselect 6;\n";
        let previous = split(old);
        let new = old.replacen("where", "(where", 1);
        let expected = split(&new);
        assert_eq!(expected.copy_data.len(), 1);
        assert_eq!(
            split_region(old, &previous, &new).as_ref(),
            Some(&expected),
            "{new:?}"
        );

        // Without the meta-command, the `(` hides the COPY data, and with a COPY above it, the
        // meta-command is data.
        for old in [
            old.replace("\\set x 1\n", ""),
            old.replace("select 5;\n", "select 5;\ncopy u from stdin;\n"),
        ] {
            let previous = split(&old);
            let new = old.replacen("where", "(where", 1);
            assert_eq!(split_edited(&old, &previous, &new), split(&new), "{new:?}");
        }
    }

    /// COPY data doesn't close the parentheses before it: in `copy t from stdin;(`, the `(`
    /// starts the next statement and stays open after the data, so the lexer is fresh at none
    /// of the statements after it. The `;` of the BEGIN ATOMIC block below is in parentheses,
    /// and so is the COPY below, which has no data. A region that starts at one of them would
    /// read a block and data. So with a `(` at each place above, an edit of each statement
    /// below splits as the whole text.
    #[test]
    fn split_edited_below_a_parenthesis_before_copy_data() {
        let above = "copy t from stdin;\n1\n\\.\nselect 1;\n";
        let below = "select 2;\nselect 3;\nselect 4;\nselect 5;\nselect 6;\n";
        for after in [
            "create function g() returns int language sql begin atomic select 1; end;\n",
            "copy u from stdin;\n2\n\\.\n",
        ] {
            for at in (0..=above.len()).filter(|&at| above.is_char_boundary(at)) {
                let old = format!("{}({}{below}{after}", &above[..at], &above[at..]);
                let previous = split(&old);
                for edited in ["select 2", "select 3", "select 4", "select 5", "select 6"] {
                    let new = old.replacen(edited, &edited[1..], 1);
                    assert_eq!(split_edited(&old, &previous, &new), split(&new), "{new:?}");
                }
            }
        }
    }

    /// A line break in a block comment after the `;` of a COPY doesn't start its data: in
    /// `copy t from stdin;/* a`, a line break and `b */-select with`, the data starts after
    /// `with`, so the lexer isn't fresh at `-select`. A region that starts there would read the
    /// data as statements. Found by the `lsp_steps` fuzz target in round 144.
    #[test]
    fn split_edited_after_a_block_comment_over_lines_after_copy() {
        let old = "copy t from stdin;/* a block\n comment */-select with\n\nselect 1;\n\\.\ndrop table t;\n";
        let previous = split(old);
        assert_eq!(previous.copy_data.len(), 1);
        let new = old.replacen("with", "with x", 1);
        let expected = split(&new);
        assert_eq!(expected.copy_data.len(), 1);
        assert_eq!(split_edited(old, &previous, &new), expected);
    }

    /// Typing a statement above another one: while the typed one doesn't parse, the first pass
    /// holds back the `create` after it, and the recovery cuts `create table` out of their range
    /// again. So whether `create table` starts a range of the first pass flips at almost every
    /// keystroke, and the region lines up only from the statement after it.
    #[test]
    fn split_edited_typing_above_a_statement() {
        let typed = "select a.id from t where a.id = 1;";
        let (before, after) = (
            "select 1;\n\nselect 2;\n\nselect 3;\n\n",
            "\ncreate table t (id int);\n\nselect 4;\n\nselect 5;\n\nselect 6;\n",
        );
        let mut old = format!("{before}{after}");
        let mut previous = split(&old);
        for end in 1..=typed.len() {
            let new = format!("{before}{}{after}", &typed[..end]);
            let expected = split(&new);
            assert_eq!(
                split_region(&old, &previous, &new).as_ref(),
                Some(&expected),
                "{new:?}"
            );
            (old, previous) = (new, expected);
        }
    }

    /// The first letter of a word typed after `select ` extends the statement `select`, which
    /// ends before the space, as typing right after `select` does, and so does typing after a
    /// comment after it.
    #[test]
    fn split_edited_new_word() {
        let document =
            |typed: &str| format!("select 1;\n\nselect 2;\n\n{typed}\n\nselect 3;\n\nselect 4;\n");
        for (before, after) in [
            ("select ", "select a"),
            ("select /* c */ ", "select /* c */ a"),
            ("select -- c\n", "select -- c\na"),
            ("select /* c */", "select /* c */;"),
        ] {
            let old = document(before);
            let previous = split(&old);
            let new = document(after);
            let expected = split(&new);
            assert_eq!(
                split_region(&old, &previous, &new).as_ref(),
                Some(&expected),
                "{new:?}"
            );
        }
    }

    /// A change that opens or closes a quote, a comment or a psql command changes the tokens
    /// after it up to where they line up with the old ones again, and only the statements up to
    /// there are split again. If they don't line up within [`change::RESYNC_BYTES_MAX`], all of
    /// the text is split.
    #[test]
    fn split_edited_resyncs_the_lexer() {
        let old = "select 1;\n\nselect a from t where b = 'x';\n\nselect 2; -- note\n\n\
                   create function f() returns int language sql as $$ select 1 $$;\n\n\
                   select 3; select 4; select 5;\n\nselect \"Name\" from t;\n\nselect 6;\n\n\
                   select 7;\n\nselect 8;\n";
        let previous = split(old);
        for new in [
            old.replace("select a from", "select * from"),
            old.replace("select a from", "select a * 2 - 1 / 3 from"),
            old.replace("b = 'x'", "b = 'xy'"),
            old.replace("b = 'x'", "b = ''"),
            old.replace("b = 'x'", "b = 'x' || 'it''s'"),
            old.replace("b = 'x'", "b = $1"),
            old.replace("-- note", "- note"),
            old.replace("-- note", "--- note"),
            old.replace("-- note", "/* note */"),
            old.replace("select 2;", "select 2 /* x */;"),
            old.replace("$$ select 1 $$", "$$ select 1; $$"),
            old.replace("$$ select 1 $$", "$f$ select 1 $f$"),
            old.replace("select 3; select 4;", "-- select 3; select 4;"),
            old.replace("select 3; select 4;", "/* select 3; */ select 4;"),
            old.replace("\"Name\"", "\"Na\"\"me\""),
            old.replace("select 6;", "\\echo 'x'\nselect 6;"),
            old.replace("select 6;", "select 6 \\gset"),
            // The tokens don't line up before the end of the text, which the region then
            // reaches.
            old.replace("b = 'x'", "b = 'x"),
            old.replace("$$ select 1 $$", "$$ select 1 $"),
            old.replace("select 7;", "/*select 7;"),
            old.replace("select 7;", "select 7 \"x;"),
        ] {
            let expected = split(&new);
            assert_eq!(
                split_region(old, &previous, &new).as_ref(),
                Some(&expected),
                "{new:?}"
            );
        }

        // A quote opened above the strings of the rest of the text pairs with each one after it,
        // so the tokens never line up again, and the text is split in full.
        let old = "select 'a';\n".repeat(change::RESYNC_BYTES_MAX / 8);
        let previous = split(&old);
        let new = old.replacen("select 'a';", "select 'a';'", 1);
        assert_eq!(split_region(&old, &previous, &new), None);
        assert_eq!(split_edited(&old, &previous, &new), split(&new));
    }

    /// Typing each of [`STATEMENTS`] character by character into a document splits only the
    /// statements around it, but for the keystrokes of a COPY, whose region holds one. The
    /// keystrokes that touch a quote, a comment or psql input are counted apart: they split the
    /// tokens up to where they line up again. [`split_edited_is_split`]'s random edits fall back
    /// for unmatched parentheses too, so they don't show how often typing does.
    #[test]
    fn split_edited_typing_statements() {
        let document: Vec<&str> = STATEMENTS
            .iter()
            .filter(|statement| !statement.contains('\\'))
            .take(10)
            .copied()
            .collect();
        let (before, after) = document.split_at(5);
        let mut keystrokes = 0;
        let mut incremental = 0;
        let (mut lexer_keystrokes, mut lexer_incremental) = (0, 0);
        let (mut copy_keystrokes, mut copy_incremental) = (0, 0);
        for typed in STATEMENTS {
            for separator in ["\n\n", "\n"] {
                let before = format!("{}\n\n", before.join("\n\n"));
                let after = format!("{separator}{}\n", after.join("\n\n"));
                let mut old = format!("{before}{after}");
                let mut previous = split(&old);
                for (at, typed_char) in typed.char_indices() {
                    let end = at + typed_char.len_utf8();
                    let new = format!("{before}{}{after}", &typed[..end]);
                    let region = split_region(&old, &previous, &new);
                    let expected = split(&new);
                    if let Some(region) = &region {
                        assert_eq!(region, &expected, "{new:?}");
                    }
                    let touches_lexer_state = typed[..end]
                        .bytes()
                        .rev()
                        .take(2)
                        .any(|byte| LEXER_STATE_BYTES.contains(&byte));
                    if typed.starts_with("copy") {
                        copy_keystrokes += 1;
                        copy_incremental += usize::from(region.is_some());
                    } else if touches_lexer_state {
                        lexer_keystrokes += 1;
                        lexer_incremental += usize::from(region.is_some());
                    } else {
                        keystrokes += 1;
                        incremental += usize::from(region.is_some());
                    }
                    (old, previous) = (new, expected);
                }
            }
        }
        println!(
            "{incremental} of {keystrokes} keystrokes split incrementally, \
             {lexer_incremental} of {lexer_keystrokes} that touch a quote, a comment or psql \
             input, and {copy_incremental} of {copy_keystrokes} of a COPY"
        );
        assert!(
            incremental * 100 >= keystrokes * 95,
            "{incremental} of {keystrokes}"
        );
        assert!(
            lexer_incremental * 100 >= lexer_keystrokes * 95,
            "{lexer_incremental} of {lexer_keystrokes}"
        );
    }

    /// Pasting each of [`STATEMENTS`] into a document, and pasting it over a statement, splits
    /// only the statements around it, quotes, comments and psql input included, but for a COPY,
    /// whose region holds one.
    #[test]
    fn split_edited_pasting_statements() {
        let document: Vec<&str> = STATEMENTS
            .iter()
            .filter(|statement| !statement.contains('\\'))
            .take(10)
            .copied()
            .collect();
        let old = format!("{}\n", document.join("\n\n"));
        let previous = split(&old);
        let (mut pastes, mut incremental) = (0, 0);
        for pasted in STATEMENTS
            .iter()
            .filter(|pasted| !pasted.starts_with("copy"))
        {
            for (at, replaced) in [(0, ""), (5, ""), (8, ""), (3, document[4])] {
                let at = old
                    .match_indices("\n\n")
                    .nth(at)
                    .map_or(0, |(at, _)| at + 2);
                let new = format!("{}{pasted}{}", &old[..at], &old[at + replaced.len()..]);
                let region = split_region(&old, &previous, &new);
                if let Some(region) = &region {
                    assert_eq!(region, &split(&new), "{new:?}");
                }
                pastes += 1;
                incremental += usize::from(region.is_some());
            }
        }
        println!("{incremental} of {pastes} pastes split incrementally");
        assert_eq!(incremental, pastes);
    }

    #[test]
    fn split_edited_is_split() {
        let seed =
            std::env::var("SPLIT_SEED").map_or(0x9e37_79b9_7f4a_7c15, |seed| seed.parse().unwrap());
        let edits: usize =
            std::env::var("SPLIT_EDITS").map_or(3_000, |edits| edits.parse().unwrap());
        let mut rng = Rng(seed);
        let mut incremental_edits = 0;
        for document_index in 0..10 {
            let mut sql = document(&mut rng, 60, document_index % 2 == 0);
            let mut previous = split(&sql);
            for _ in 0..edits / 10 {
                // Sometimes two edits at once, which the region has to cover together.
                let mut new = edit(&mut rng, &sql);
                if rng.below(4) == 0 {
                    new = edit(&mut rng, &new);
                }
                let expected = split(&new);
                let edited = split_edited(&sql, &previous, &new);
                assert_eq!(
                    edited, expected,
                    "document {document_index}, from\n{sql}\nto\n{new}"
                );
                incremental_edits += usize::from(split_region(&sql, &previous, &new).is_some());
                sql = new;
                previous = edited;
            }
        }
        // Most edits are split incrementally; the others fall back to a full split. 30% rather
        // than a third: the random `(` and `)` pile up unmatched parentheses over the edits of a
        // document, which a real file doesn't, and a change that closes a `(` before the region
        // or opens one that a `)` after it closes is split in full.
        println!("{incremental_edits} of {edits} edits split incrementally");
        assert!(
            incremental_edits * 10 > edits * 3,
            "{incremental_edits} of {edits}"
        );
    }
}
