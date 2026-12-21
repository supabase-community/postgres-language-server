mod common;
mod ddl;
mod dml;
mod plpgsql;
mod start;

pub(crate) use common::source;
pub(crate) use plpgsql::PlpgsqlSplitter;

use std::cell::OnceCell;

use pgls_lexer::{KeywordCategory, Lexed, SyntaxKind};
use pgls_text_size::{TextRange, TextSize};

use crate::ParseVerdicts;
use crate::splitter::common::{ReachedEOFException, SplitterResult};

pub(crate) struct SplitResult {
    pub ranges: Vec<TextRange>,
    pub errors: Vec<SplitError>,
    /// The statement keywords after a token that needs an operand, see [`Splitter::at_operand`].
    pub operand_keywords: OperandKeywords,
    /// The statement keywords after a statement that doesn't parse, see
    /// [`Splitter::after_unfinished_statement`], or after a name that ends one that does, see
    /// [`Splitter::after_name_keyword`].
    pub unfinished_keywords: OperandKeywords,
}

impl SplitResult {
    /// Whether the pass held back a statement keyword in `range`, see [`HoldBack`].
    pub(crate) fn holds_back(&self, range: TextRange) -> bool {
        self.operand_keywords.any_in(range) || self.unfinished_keywords.any_in(range)
    }
}

/// The offsets of the statement keywords after a token that needs an operand, in order, see
/// [`Splitter::at_operand`].
#[derive(Debug, Default)]
pub(crate) struct OperandKeywords(Vec<TextSize>);

impl OperandKeywords {
    /// Whether one of the keywords is in `range`.
    pub(crate) fn any_in(&self, range: TextRange) -> bool {
        let first = self.0.partition_point(|&offset| offset < range.start());
        self.0
            .get(first)
            .is_some_and(|&offset| offset < range.end())
    }

    /// Whether `range` starts at one of the keywords.
    pub(crate) fn start(&self, range: TextRange) -> bool {
        self.0.binary_search(&range.start()).is_ok()
    }
}

pub(crate) static TRIVIA_TOKENS: &[SyntaxKind] = &[
    SyntaxKind::SPACE,
    SyntaxKind::TAB,
    SyntaxKind::VERTICAL_TAB,
    SyntaxKind::FORM_FEED,
    SyntaxKind::COMMENT,
    // LINE_ENDING is relevant
];

/// Whether `kind` is a `ColId`, a name Postgres accepts for a table or column:
/// an identifier, or an unreserved or column name keyword.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17632
fn is_col_id(kind: SyntaxKind) -> bool {
    kind == SyntaxKind::IDENT
        || matches!(
            kind.keyword_category(),
            Some(KeywordCategory::Unreserved | KeywordCategory::ColName)
        )
}

/// Tokens a statement can't end with, besides the operators, see [`OPERATOR_CHARS`]: punctuation
/// and keywords that need an operand or a name after them. A statement keyword after one of them
/// is an operand or a name, e.g. the column in `where update = 1` or `select id, alter from t`,
/// unless the statement before it is unfinished and misses its `;`. `SELECT` can end a statement,
/// but is followed by its target list in practice, e.g. `select update, delete from permissions`.
static NEEDS_OPERAND: &[SyntaxKind] = &[
    SyntaxKind::COMMA,
    SyntaxKind::DOT,
    SyntaxKind::L_PAREN,
    SyntaxKind::L_BRACK,
    SyntaxKind::COLON,
    SyntaxKind::DOUBLE_COLON,
    SyntaxKind::COLON_EQUALS,
    SyntaxKind::OPERATOR,
    SyntaxKind::SELECT_KW,
    // Followed by the table, also one named `update`, e.g. `UPDATE update t SET ...`. It ends a
    // statement only in a lock, `FOR UPDATE`.
    SyntaxKind::UPDATE_KW,
    SyntaxKind::DISTINCT_KW,
    // Followed by a window, also one named `delete`, e.g. `count(*) OVER delete`.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16397
    SyntaxKind::OVER_KW,
    SyntaxKind::FROM_KW,
    SyntaxKind::JOIN_KW,
    SyntaxKind::ON_KW,
    SyntaxKind::USING_KW,
    SyntaxKind::WHERE_KW,
    SyntaxKind::HAVING_KW,
    SyntaxKind::BY_KW,
    SyntaxKind::SET_KW,
    SyntaxKind::INTO_KW,
    SyntaxKind::TABLE_KW,
    SyntaxKind::RETURNING_KW,
    SyntaxKind::AS_KW,
    SyntaxKind::AND_KW,
    SyntaxKind::OR_KW,
    SyntaxKind::NOT_KW,
    SyntaxKind::IS_KW,
    SyntaxKind::IN_KW,
    SyntaxKind::LIKE_KW,
    SyntaxKind::ILIKE_KW,
    SyntaxKind::BETWEEN_KW,
    SyntaxKind::WHEN_KW,
    SyntaxKind::THEN_KW,
    SyntaxKind::ELSE_KW,
];

/// The tokens of Postgres' operator characters, `op_chars`. Postgres reads a run of them as one
/// operator.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L367-L368
static OPERATOR_CHARS: &[SyntaxKind] = &[
    SyntaxKind::TILDE,
    SyntaxKind::BANG,
    SyntaxKind::AT,
    SyntaxKind::POUND,
    SyntaxKind::CARET,
    SyntaxKind::AMP,
    SyntaxKind::PIPE,
    SyntaxKind::BACKTICK,
    SyntaxKind::QUESTION,
    SyntaxKind::PLUS,
    SyntaxKind::MINUS,
    SyntaxKind::STAR,
    SyntaxKind::SLASH,
    SyntaxKind::PERCENT,
    SyntaxKind::L_ANGLE,
    SyntaxKind::R_ANGLE,
    SyntaxKind::EQ,
];

/// The longest statement before a statement keyword that [`Splitter::statement_parses`]
/// parses, in bytes. A statement is rarely longer; beyond it, the keyword starts a statement, or
/// the last keyword the statement holds back does, see [`Splitter::cut_back`].
const UNFINISHED_STATEMENT_LEN_MAX: usize = 8 * 1024;

/// The most times [`Splitter::statement_parses`] parses the start of one statement. A
/// statement rarely has more than one statement keyword as a name; the limit bounds the parses of
/// a long run of them without a `;`. After it, a keyword after a statement that doesn't parse is
/// held back, unless the statement goes over a blank line, see
/// [`Splitter::after_unfinished_statement`] and [`Splitter::cut_back`].
const UNFINISHED_STATEMENT_PARSES_MAX: usize = 4;

/// The statement keywords that [`Splitter::unknown`] holds back: it notes them, and
/// [`crate::split`] decides with Postgres' parser whether they start a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoldBack {
    /// Those after a token that needs an operand, see [`Splitter::at_operand`], and those after a
    /// statement that doesn't parse, see [`Splitter::after_unfinished_statement`].
    All,
    /// Only those after a token that needs an operand.
    Operands,
    /// None: each starts a statement.
    Nothing,
}

impl HoldBack {
    /// Whether a statement keyword after a token that needs an operand, if `operand`, or after a
    /// statement that doesn't parse, is held back.
    pub(crate) fn holds(self, operand: bool) -> bool {
        match self {
            HoldBack::All => true,
            HoldBack::Operands => operand,
            HoldBack::Nothing => false,
        }
    }
}

/// Internal error type used during splitting
#[derive(Debug, Clone)]
pub struct SplitError {
    pub msg: String,
    pub token: usize,
}

#[derive(Debug)]
pub(crate) struct Splitter<'a> {
    lexed: &'a Lexed<'a>,
    current_pos: usize,
    stmt_ranges: Vec<(usize, usize)>,
    errors: Vec<SplitError>,
    current_stmt_start: Option<usize>,
    /// Whether a blank line terminates the current statement.
    blank_line_is_boundary: bool,
    /// The statement keywords that continue the statement, see [`HoldBack`].
    hold_back: HoldBack,
    /// The tokens of the statement keywords after a token that needs an operand.
    operand_keywords: Vec<usize>,
    /// The tokens of the statement keywords after a statement that doesn't parse, or after a
    /// name that ends one that does.
    unfinished_keywords: Vec<usize>,
    /// How often [`Splitter::statement_parses`] parsed the start of the current
    /// statement.
    unfinished_statement_parses: usize,
    /// The verdicts [`Splitter::statement_parses`] parses through, and the offset of `lexed` in
    /// the text they are for.
    verdicts: Option<(&'a mut ParseVerdicts, TextSize)>,
    /// The `(` tokens that no `)` closes, see [`Splitter::unclosed_parens`].
    unclosed_parens: OnceCell<Vec<usize>>,
    /// The blank line tokens, see [`Splitter::blank_line_between`].
    blank_lines: OnceCell<Vec<usize>>,
    /// The last statement keyword held back that may start a statement: one after a statement
    /// that doesn't parse, or after a keyword that can end one as a name, see
    /// [`Splitter::cut_back`].
    held_start: Option<usize>,
}

impl<'a> Splitter<'a> {
    /// Splits on `;` and on structural statement starts. If `blank_line_is_boundary`, a blank
    /// line is a statement boundary too: a recovery pass on fragments PostgreSQL cannot parse,
    /// where there is no better signal to resynchronize on. The statement keywords of `hold_back`
    /// don't start a statement, see [`HoldBack`]. With `verdicts`, statements are parsed through
    /// them, with `lexed` at the given offset of the text they are for.
    pub(crate) fn new(
        lexed: &'a Lexed<'a>,
        blank_line_is_boundary: bool,
        hold_back: HoldBack,
        verdicts: Option<(&'a mut ParseVerdicts, TextSize)>,
    ) -> Self {
        Self {
            lexed,
            current_pos: 0,
            stmt_ranges: Vec::new(),
            errors: Vec::new(),
            current_stmt_start: None,
            blank_line_is_boundary,
            hold_back,
            operand_keywords: Vec::new(),
            unfinished_keywords: Vec::new(),
            unfinished_statement_parses: 0,
            verdicts,
            unclosed_parens: OnceCell::new(),
            blank_lines: OnceCell::new(),
            held_start: None,
        }
    }

    pub(crate) fn finish(self) -> SplitResult {
        let ranges = self
            .stmt_ranges
            .iter()
            .map(|(start_token_pos, end_token_pos)| {
                let from = self.lexed.range(*start_token_pos).start();
                let to = self.lexed.range(*end_token_pos).end();
                TextRange::new(from, to)
            })
            .collect();

        let offsets = |tokens: &[usize]| {
            OperandKeywords(
                tokens
                    .iter()
                    .map(|&token| self.lexed.range(token).start())
                    .collect(),
            )
        };
        let operand_keywords = offsets(&self.operand_keywords);
        let unfinished_keywords = offsets(&self.unfinished_keywords);

        SplitResult {
            ranges,
            errors: self.errors,
            operand_keywords,
            unfinished_keywords,
        }
    }

    /// Whether the statement keyword at the current token is an operand or a name: a reserved
    /// one only as a column label, see [`Splitter::at_label`], and an unreserved one after a
    /// token that needs an operand, see [`Splitter::needs_operand`].
    pub(crate) fn at_operand(&self) -> bool {
        if self.current().keyword_category() == Some(KeywordCategory::Reserved) {
            return self.at_label();
        }
        self.prev_non_trivia(self.current_pos)
            .is_some_and(|prev| self.needs_operand(prev))
    }

    /// Whether the statement before the statement keyword at the current token doesn't parse:
    /// a statement starts at the keyword only after a finished one, so the keyword may be a
    /// name in it, like the cursor in `DECLARE update CURSOR ...`, the table in `COPY delete
    /// FROM stdin` or the type in `ADD COLUMN c update`. Wherever the grammar takes a name, the
    /// tokens before it don't make a statement. If the statement with the keyword parses, it's
    /// one statement, see [`crate::split`]. Beyond [`UNFINISHED_STATEMENT_LEN_MAX`], the keyword
    /// starts a statement, see [`Splitter::cut_back`]. Past [`UNFINISHED_STATEMENT_PARSES_MAX`],
    /// the statement already goes on over keywords that may start one, like each `ALTER` after
    /// the name `UPDATE` in `ALTER EXTENSION x UPDATE` lines without a `;`, so the keyword is held
    /// back too: a cut here is final, and [`crate::split`] cuts the statement where it doesn't
    /// parse. A statement over a blank line is cut there by the recovery pass, which splits the
    /// rest with parses of its own but keeps a statement over the blank line only if it parses, so
    /// there the keyword starts a statement, see [`Splitter::cut_back`].
    pub(crate) fn after_unfinished_statement(&mut self) -> bool {
        match self.statement_parses(self.current_pos) {
            Some(parses) => !parses,
            None => {
                let Some(start) = self.current_stmt_start else {
                    return false;
                };
                if self.unfinished_statement_parses == UNFINISHED_STATEMENT_PARSES_MAX
                    && self.lexed.text_between(start, self.current_pos).len()
                        <= UNFINISHED_STATEMENT_LEN_MAX
                    && !self.blank_line_between(start, self.current_pos)
                {
                    return true;
                }
                self.cut_back(start)
            }
        }
    }

    /// Whether the statement keyword at the current token, beyond the limits of
    /// [`Splitter::statement_parses`], is in a statement that starts at the last keyword that the
    /// statement from `start` holds back and that may start one, see [`Splitter::held_start`].
    /// Then the statement is cut before that keyword, and the next one goes on from there. A cut
    /// in a pass is final, so a cut before the current keyword where it's a name leaves it on
    /// its own, like the `UPDATE` of an `ALTER EXTENSION x UPDATE` line without a `;` after
    /// hundreds of them. The statement from the `ALTER` after the name `UPDATE` of the line before
    /// doesn't parse up to it, and the `UPDATE` belongs to it. [`crate::split`] cuts the statement
    /// before the cut where it doesn't parse, as for any statement that holds back a keyword.
    ///
    /// Where neither the statement nor the one from the held-back keyword parses up to the
    /// keyword, it cuts there. Where one of them parses, the keyword can start a statement after
    /// it, like the `select` after a long `select ... order by update nulls first`, so it doesn't.
    /// The statement from the held-back keyword is at most [`UNFINISHED_STATEMENT_LEN_MAX`] bytes
    /// long. The walk goes on at the keyword, so the tokens after the held-back keyword are read
    /// as in the statement before.
    ///
    /// Cost: two parses, once per statement: one of at most [`UNFINISHED_STATEMENT_LEN_MAX`]
    /// bytes, which counts as a parse of the statement after the cut, and one of the statement.
    /// The statements cut so overlap by at most [`UNFINISHED_STATEMENT_LEN_MAX`] bytes, so each
    /// byte is parsed here at most three times.
    fn cut_back(&mut self, start: usize) -> bool {
        let keyword = self.current_pos;
        let Some(held) = self.held_start.filter(|&held| held > start) else {
            return false;
        };
        debug_assert!(held < keyword, "a keyword held back after the current one");
        if self.lexed.text_between(held, keyword).len() > UNFINISHED_STATEMENT_LEN_MAX
            || self.parses_between(held, keyword)
            || self.parses_between(start, keyword)
        {
            return false;
        }
        tracing::debug!(
            "splitter: cutting a statement of {} bytes at the last keyword it holds back, \
             beyond {UNFINISHED_STATEMENT_PARSES_MAX} parses or {UNFINISHED_STATEMENT_LEN_MAX} \
             bytes",
            self.lexed.text_between(start, held).len()
        );
        // The start token isn't trivia, so this finds it at the latest.
        let end = self.prev_non_trivia(held).unwrap_or(start);
        debug_assert!(
            start <= end && end < held,
            "the statement before the cut is empty"
        );
        self.stmt_ranges.push((start, end));
        self.current_stmt_start = Some(held);
        self.unfinished_statement_parses = 1;
        true
    }

    /// Whether a blank line is between the tokens at `start` and `end`. A blank line is trivia in
    /// the first pass and ends the statement in the recovery pass, see [`Splitter::is_trivia`].
    ///
    /// Cost: on first use, one walk over the tokens and a token index per blank line, then a
    /// binary search.
    fn blank_line_between(&self, start: usize, end: usize) -> bool {
        let blank_lines = self.blank_lines.get_or_init(|| {
            (0..self.lexed.len())
                .filter(|&idx| {
                    self.kind(idx) == SyntaxKind::LINE_ENDING
                        && self.lexed.line_ending_count(idx) >= 2
                })
                .collect()
        });
        let first = blank_lines.partition_point(|&idx| idx <= start);
        blank_lines.get(first).is_some_and(|&idx| idx < end)
    }

    /// Whether the statement before the statement keyword at the current token parses, so the
    /// token before the keyword ends it, e.g. the cursor `also` in `MOVE also` rather than the
    /// `ALSO` of a rule's `DO ALSO`. Beyond the limits of [`Splitter::statement_parses`], it
    /// doesn't.
    pub(crate) fn after_finished_statement(&mut self) -> bool {
        self.statement_parses(self.current_pos) == Some(true)
    }

    /// Whether the statement keyword at the current token, after a statement that doesn't parse,
    /// is a name that finishes it before another statement keyword, e.g. the table `update` of
    /// `LOCK update` before `UPDATE t SET a = 1`, rather than the start of `UPDATE update t SET
    /// a = 1` after `LOCK`: only the cut after it leaves statements that parse. Beyond the limits
    /// of [`Splitter::statement_parses`], it isn't.
    pub(crate) fn finishes_unfinished_statement(&mut self) -> bool {
        start::StatementStart::of(self.look_ahead()).is_some()
            && self.statement_parses(self.current_pos + 1) == Some(true)
    }

    /// Whether the token before the current one is a keyword that can end a statement as a name
    /// or a value, e.g. the cursor `also` in `MOVE also`. A reserved keyword that's no column
    /// label without `AS`, like the `AS`, `ON`, `GRANT`, `FOR` and `UNION` before a statement
    /// keyword, is a name only after `AS` or a `.`, e.g. `x.on`. Elsewhere, only `ON` ends a
    /// statement, as the value of a setting, e.g. `SET geqo = on` or `SET x TO a, on`, or of an
    /// option of `CREATE DATABASE` or `ALTER DATABASE`, also without `=`, e.g. `ALTER DATABASE d
    /// x on`. Its other places as a value are in parentheses. `ALL` and `DISTINCT` are column
    /// labels, but not after `UNION`, `INTERSECT` or `EXCEPT`, where a query has to follow, e.g.
    /// `UNION ALL SELECT`, unless that keyword is a name itself, e.g. `x.union all`.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1828
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11410
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12935
    pub(crate) fn after_name_keyword(&self) -> bool {
        let Some(prev) = self.prev_non_trivia(self.current_pos) else {
            return false;
        };
        let kind = self.kind(prev);
        let before = self.prev_non_trivia(prev);
        if matches!(kind, SyntaxKind::ALL_KW | SyntaxKind::DISTINCT_KW)
            && let Some(set_operation) = before
            && matches!(
                self.kind(set_operation),
                SyntaxKind::UNION_KW | SyntaxKind::INTERSECT_KW | SyntaxKind::EXCEPT_KW
            )
        {
            return self.prev_non_trivia(set_operation).is_some_and(|before| {
                matches!(self.kind(before), SyntaxKind::AS_KW | SyntaxKind::DOT)
            });
        }
        if kind.keyword_category() != Some(KeywordCategory::Reserved) || kind.is_bare_label() {
            return kind.is_keyword();
        }
        match before.map(|before| self.kind(before)) {
            Some(SyntaxKind::AS_KW | SyntaxKind::DOT) => true,
            Some(SyntaxKind::EQ | SyntaxKind::TO_KW | SyntaxKind::COMMA) => {
                kind == SyntaxKind::ON_KW
            }
            _ => kind == SyntaxKind::ON_KW && self.in_database_statement(),
        }
    }

    /// Whether the current statement is `CREATE DATABASE` or `ALTER DATABASE`: its second token
    /// is `DATABASE`. Where blank lines cut, the statement can start before the blank line it
    /// follows, e.g. the options after `CREATE` and a blank line, so it can be one whatever its
    /// tokens.
    fn in_database_statement(&self) -> bool {
        self.blank_line_is_boundary
            || self
                .current_stmt_start
                .and_then(|start| (start + 1..self.current_pos).find(|&idx| !self.is_trivia(idx)))
                .is_some_and(|idx| self.kind(idx) == SyntaxKind::DATABASE_KW)
    }

    /// Whether the current statement creates a routine, `CREATE [OR REPLACE] FUNCTION |
    /// PROCEDURE`, the only statement with a `BEGIN ATOMIC` body. Like psql, which tracks `BEGIN`
    /// only there. Elsewhere `begin atomic` are names, e.g. the column `begin` and its label
    /// `atomic` in `SELECT begin atomic`. Looks at its first four tokens.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8859
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L1079
    fn in_create_routine(&self) -> bool {
        let Some(start) = self.current_stmt_start else {
            return false;
        };
        let mut kinds = (start..self.current_pos)
            .filter(|&idx| !self.is_trivia(idx))
            .map(|idx| self.kind(idx));
        let routine = |kind| {
            matches!(
                kind,
                Some(SyntaxKind::FUNCTION_KW | SyntaxKind::PROCEDURE_KW)
            )
        };
        kinds.next() == Some(SyntaxKind::CREATE_KW)
            && match kinds.next() {
                Some(SyntaxKind::OR_KW) => {
                    kinds.next() == Some(SyntaxKind::REPLACE_KW) && routine(kinds.next())
                }
                kind => routine(kind),
            }
    }

    /// Whether the statement up to the token at `end` parses, or `None` beyond the limits.
    ///
    /// Cost: a parse of the statement up to that token, unless the verdicts have it, at most
    /// [`UNFINISHED_STATEMENT_PARSES_MAX`] times per statement and only if it's at most
    /// [`UNFINISHED_STATEMENT_LEN_MAX`] bytes long.
    fn statement_parses(&mut self, end: usize) -> Option<bool> {
        let start = self.current_stmt_start?;
        let statement = self.lexed.text_between(start, end);
        if statement.len() > UNFINISHED_STATEMENT_LEN_MAX
            || self.unfinished_statement_parses == UNFINISHED_STATEMENT_PARSES_MAX
        {
            tracing::debug!(
                "splitter: no parse of a statement of {} bytes before a statement keyword, \
                 beyond {UNFINISHED_STATEMENT_PARSES_MAX} parses or \
                 {UNFINISHED_STATEMENT_LEN_MAX} bytes",
                statement.len()
            );
            return None;
        }
        self.unfinished_statement_parses += 1;
        Some(self.parses_between(start, end))
    }

    /// Whether the text from the token at `start` up to the token at `end` parses, through the
    /// verdicts if there are any.
    ///
    /// Cost: a parse of the text, unless the verdicts have it.
    fn parses_between(&mut self, start: usize, end: usize) -> bool {
        let statement = self.lexed.text_between(start, end);
        match &mut self.verdicts {
            Some((verdicts, offset)) => {
                let range = TextRange::new(
                    self.lexed.range(start).start(),
                    self.lexed.range(end).start(),
                );
                verdicts.parses(range + *offset, statement)
            }
            None => crate::parses(statement),
        }
    }

    /// Whether the token at `idx` needs an operand after it, see [`NEEDS_OPERAND`] and
    /// [`OPERATOR_CHARS`], or a name, see [`start::ALTER_OBJECTS`]. A `*` only if it multiplies, e.g. `2*`: on its own it can end a
    /// statement, e.g. `select *` or `select t.*`. In an operator of several characters, e.g. `~*`,
    /// it is part of an `OPERATOR` token.
    /// A `*` after an operand is `a_expr '*' a_expr`:
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14988
    fn needs_operand(&self, idx: usize) -> bool {
        match self.kind(idx) {
            SyntaxKind::STAR => self
                .prev_non_trivia(idx)
                .is_some_and(|before| self.ends_operand(before)),
            kind => {
                NEEDS_OPERAND.contains(&kind)
                    || OPERATOR_CHARS.contains(&kind)
                    || start::ALTER_OBJECTS.contains(&kind)
            }
        }
    }

    /// Whether the token at `idx` ends an operand: a name, a constant, a parameter, a `)` or a
    /// `]`, or a keyword that is an expression on its own, like `null` or `current_user`
    /// ([`AexprConst`] and [`SQLValueFunction`]). Other keywords are left out, as many of them
    /// need an operand after them.
    ///
    /// [`AexprConst`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17354
    /// [`SQLValueFunction`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15820
    fn ends_operand(&self, idx: usize) -> bool {
        matches!(
            self.kind(idx),
            SyntaxKind::NULL_KW
                | SyntaxKind::TRUE_KW
                | SyntaxKind::FALSE_KW
                | SyntaxKind::CURRENT_DATE_KW
                | SyntaxKind::CURRENT_TIME_KW
                | SyntaxKind::CURRENT_TIMESTAMP_KW
                | SyntaxKind::LOCALTIME_KW
                | SyntaxKind::LOCALTIMESTAMP_KW
                | SyntaxKind::CURRENT_ROLE_KW
                | SyntaxKind::CURRENT_USER_KW
                | SyntaxKind::SESSION_USER_KW
                | SyntaxKind::SYSTEM_USER_KW
                | SyntaxKind::USER_KW
                | SyntaxKind::CURRENT_CATALOG_KW
                | SyntaxKind::CURRENT_SCHEMA_KW
                | SyntaxKind::INT_NUMBER
                | SyntaxKind::FLOAT_NUMBER
                | SyntaxKind::IDENT
                | SyntaxKind::STRING
                | SyntaxKind::ESC_STRING
                | SyntaxKind::BIT_STRING
                | SyntaxKind::BYTE_STRING
                | SyntaxKind::DOLLAR_QUOTED_STRING
                | SyntaxKind::POSITIONAL_PARAM
                | SyntaxKind::NAMED_PARAM
                | SyntaxKind::R_PAREN
                | SyntaxKind::R_BRACK
        )
    }

    pub(crate) fn start_stmt(&mut self) {
        assert!(
            self.current_stmt_start.is_none(),
            "cannot start statement within statement",
        );
        self.current_stmt_start = Some(self.current_pos);
        self.unfinished_statement_parses = 0;
    }

    pub(crate) fn close_stmt(&mut self) {
        assert!(
            self.current_stmt_start.is_some(),
            "Must start statement before closing it."
        );

        let Some(start_token_pos) = self.current_stmt_start else {
            return;
        };

        assert!(
            self.current_pos > start_token_pos,
            "Must close the statement on a token that's later than the start token: {} > {}",
            self.current_pos,
            start_token_pos
        );

        // The start token isn't trivia, so this finds it at the latest.
        let end_token_pos = self
            .prev_non_trivia(self.current_pos)
            .unwrap_or(start_token_pos);

        self.stmt_ranges.push((start_token_pos, end_token_pos));

        self.current_stmt_start = None;
    }

    /// The kind of the current token. psql input that isn't SQL, a meta-command or COPY data, is
    /// `EOF` here: it ends the statement before it wherever it is, e.g. the query that `\gset`
    /// sends in `select 1 \gset`. Only [`source`] sees it, and skips it.
    fn current(&self) -> SyntaxKind {
        match self.lexed.kind(self.current_pos) {
            SyntaxKind::META_COMMAND | SyntaxKind::COPY_DATA => SyntaxKind::EOF,
            kind => kind,
        }
    }

    /// Moves past the psql meta-command or COPY data at the current token, which belong to no
    /// statement.
    fn skip_psql_input(&mut self) {
        debug_assert!(matches!(
            self.lexed.kind(self.current_pos),
            SyntaxKind::META_COMMAND | SyntaxKind::COPY_DATA
        ));
        self.current_pos += 1;
    }

    fn eat(&mut self, kind: SyntaxKind) -> Result<bool, ReachedEOFException> {
        if self.current() == kind {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn kind(&self, idx: usize) -> SyntaxKind {
        self.lexed.kind(idx)
    }

    /// Advances the parser to the next relevant token and returns it.
    ///
    /// NOTE: This will skip trivia tokens.
    fn advance(&mut self) -> Result<SyntaxKind, ReachedEOFException> {
        if self.current() == SyntaxKind::EOF {
            return Err(ReachedEOFException);
        }

        // The EOF token isn't trivia, so this finds it at the latest.
        let Some(pos) = (self.current_pos + 1..self.lexed.len()).find(|&idx| !self.is_trivia(idx))
        else {
            return Err(ReachedEOFException);
        };

        self.current_pos = pos;
        Ok(self.lexed.kind(pos))
    }

    /// Advances the parser by exactly one token and returns it.
    ///
    /// NOTE: Unlike [`advance`], this does NOT skip trivia tokens. Use this
    /// when the caller needs to walk the raw token stream (e.g. searching
    /// for a single-newline `LINE_ENDING`, which `advance` would skip).
    fn step(&mut self) -> Result<SyntaxKind, ReachedEOFException> {
        if self.current() == SyntaxKind::EOF {
            return Err(ReachedEOFException);
        }

        self.current_pos += 1;
        Ok(self.lexed.kind(self.current_pos))
    }

    /// The next token, ignoring trivia, or EOF at the end.
    fn look_ahead(&self) -> SyntaxKind {
        self.nth(1)
    }

    /// The `n`th token after the current one (`n` starts at 1), ignoring trivia, or EOF after
    /// the end. Looks at most `n` tokens ahead, so it costs no more than [`look_ahead`] for a
    /// constant `n`.
    fn nth(&self, n: usize) -> SyntaxKind {
        (self.current_pos + 1..self.lexed.len())
            .filter(|&idx| !self.is_trivia(idx))
            .nth(n.saturating_sub(1))
            .map_or(SyntaxKind::EOF, |pos| self.lexed.kind(pos))
    }

    /// The previous token, ignoring trivia, or `None` at the start.
    fn look_back(&self) -> Option<SyntaxKind> {
        self.prev_non_trivia(self.current_pos)
            .map(|idx| self.lexed.kind(idx))
    }

    /// The last token before `idx` that isn't trivia.
    fn prev_non_trivia(&self, idx: usize) -> Option<usize> {
        (0..idx).rev().find(|&idx| !self.is_trivia(idx))
    }

    fn is_trivia(&self, idx: usize) -> bool {
        match self.lexed.kind(idx) {
            k if TRIVIA_TOKENS.contains(&k) => true,
            SyntaxKind::LINE_ENDING => {
                !self.blank_line_is_boundary || self.lexed.line_ending_count(idx) < 2
            }
            _ => false,
        }
    }

    /// Like [`expect`] for a `ColId`, see [`is_col_id`].
    fn expect_col_id(&mut self) -> SplitterResult {
        if is_col_id(self.current()) {
            self.advance()?;
            Ok(())
        } else {
            self.expect(SyntaxKind::IDENT)
        }
    }

    /// Will advance if the `kind` matches the current token.
    /// Otherwise, will add a diagnostic to the internal `errors`.
    fn expect(&mut self, kind: SyntaxKind) -> SplitterResult {
        if self.current() == kind {
            self.advance()?;
        } else {
            let token = if self.current() == SyntaxKind::EOF {
                self.current_pos - 1
            } else {
                self.current_pos
            };

            self.errors.push(SplitError {
                msg: format!("Expected {}", kind.description()),
                token,
            });
        };

        Ok(())
    }
}
