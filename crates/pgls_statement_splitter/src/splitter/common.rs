use super::{TRIVIA_TOKENS, is_col_id};
use pgls_lexer::SyntaxKind;

use super::{
    Splitter,
    ddl::{alter, create},
    dml::{cte, explain, query},
};

/// The statement ends before the current token: at the end of the text, or at a blank line in a
/// parenthesis that's never closed, see [`Splitter::parenthesis`].
#[derive(Debug)]
pub(crate) struct ReachedEOFException;

pub(crate) type SplitterResult = std::result::Result<(), ReachedEOFException>;

pub(crate) fn source(p: &mut Splitter) -> SplitterResult {
    loop {
        match p.kind(p.current_pos) {
            SyntaxKind::EOF => {
                break;
            }
            SyntaxKind::META_COMMAND | SyntaxKind::COPY_DATA => {
                p.skip_psql_input();
            }
            kind if TRIVIA_TOKENS.contains(&kind) || kind == SyntaxKind::LINE_ENDING => {
                p.advance()?;
            }
            // An empty statement, e.g. the second `;` of `select 1;;`, which Postgres discards.
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1116
            SyntaxKind::SEMICOLON => {
                p.advance()?;
            }
            _ => {
                statement(p)?;
            }
        }
    }

    Ok(())
}

pub(crate) fn statement(p: &mut Splitter) -> SplitterResult {
    p.start_stmt();

    // Currently, Err means that we reached EOF.
    // Regardless of whether we reach EOF or we complete the statement, we want to close it.
    // We might want to handle other kinds of errors differently in the future.
    let _ = match p.current() {
        SyntaxKind::WITH_KW => cte(p),
        SyntaxKind::SELECT_KW
        | SyntaxKind::INSERT_KW
        | SyntaxKind::UPDATE_KW
        | SyntaxKind::DELETE_KW => query(p),
        SyntaxKind::CREATE_KW => create(p),
        SyntaxKind::ALTER_KW => alter(p),
        SyntaxKind::EXPLAIN_KW => explain(p),
        kind => p.unknown(kind),
    };

    p.close_stmt();

    Ok(())
}

impl Splitter<'_> {
    /// The keywords that open and close the blocks that [`Splitter::block`] skips. Like the
    /// statement keywords, Postgres reads them as names in places, e.g. `end` as a column label
    /// without `AS`.
    #[cfg(feature = "testing")]
    pub(crate) const BLOCK_KEYWORDS: [SyntaxKind; 3] = [
        SyntaxKind::BEGIN_KW,
        SyntaxKind::CASE_KW,
        SyntaxKind::END_KW,
    ];

    /// Skips the `BEGIN ATOMIC ... END` body of a function, or a `CASE ... END` expression,
    /// including the `CASE` expressions nested in it.
    ///
    /// `CASE` also ends with `END`, so it opens a level just like `BEGIN`, which is how psql finds
    /// the end of the statement:
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L1080
    ///
    /// A statement of a `BEGIN ATOMIC` body can be a function with a body of its own, which opens
    /// another level. An expression holds no body, so the `CASE`s are the innermost levels, and a
    /// `begin` in one is a column name, as `begin` is an unreserved keyword. Each statement of a
    /// body ends with a `;`, so outside a `CASE` its `END` follows a `;` or `ATOMIC`: after
    /// anything else, `end` is a column label without `AS`, e.g. `SELECT t end;`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8859
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8874
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17259
    ///
    /// The depths are counters, so nesting costs neither stack nor memory, and every iteration
    /// moves by one token.
    fn block(&mut self) -> SplitterResult {
        let atomic = self.current() == SyntaxKind::BEGIN_KW;
        self.advance()?;

        let (mut atomic_depth, mut case_depth): (usize, usize) =
            if atomic { (1, 0) } else { (0, 1) };
        // The parentheses open in a `CASE` outside `BEGIN ATOMIC`, which can hold a query.
        let mut paren_depth: usize = 0;

        loop {
            match self.current() {
                // No expression holds a `;`, so outside `BEGIN ATOMIC` it ends the statement even
                // in a `CASE`, as in psql, which tracks `CASE` only in a `BEGIN` body. The `case`
                // was a column label after a keyword, e.g. `select before case;`, or isn't
                // finished.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L1077
                SyntaxKind::SEMICOLON if !atomic => break,
                // At a statement keyword outside parentheses, other than as a label after `AS` or
                // a `.`, a statement that ends in an open `CASE` doesn't parse. If the statement
                // up to it parses, the `case` was a column label, e.g. the `case` after the column
                // `int` in `select#int case SELECT 1` or after `class` in `select class case
                // INSERT INTO t ...`, and the caller decides whether the keyword starts a
                // statement. If not, the `CASE` isn't finished, e.g. `select case when select 2`,
                // and stays one statement. No expression holds the reserved `SELECT` or `CREATE`
                // outside parentheses, as a query in an expression is in parentheses, nor an
                // unreserved one before the token that makes it a statement start, e.g. `INSERT
                // INTO`, see [`Splitter::statement_start`], so valid SQL rarely costs a parse.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15557
                _ if !atomic
                    && paren_depth == 0
                    && self.statement_start(&[]).is_some()
                    && !self.at_label()
                    && self.after_finished_statement() =>
                {
                    break;
                }
                SyntaxKind::L_PAREN if !atomic => paren_depth += 1,
                SyntaxKind::R_PAREN if !atomic => paren_depth = paren_depth.saturating_sub(1),
                SyntaxKind::CASE_KW if self.opens_case() => case_depth += 1,
                SyntaxKind::BEGIN_KW
                    if case_depth == 0
                        && !self.at_label()
                        && self.look_ahead() == SyntaxKind::ATOMIC_KW =>
                {
                    atomic_depth += 1
                }
                SyntaxKind::END_KW
                    if !self.at_label()
                        && (case_depth > 0
                            || matches!(
                                self.look_back(),
                                Some(SyntaxKind::SEMICOLON | SyntaxKind::ATOMIC_KW)
                            )) =>
                {
                    self.advance()?;
                    // A `case` after the `END` of a `CASE` expression is its column label without
                    // `AS`, e.g. `SELECT CASE WHEN a THEN b END case;`, and does not open another
                    // level.
                    if atomic {
                        self.eat(SyntaxKind::CASE_KW)?;
                    }
                    if case_depth > 0 {
                        case_depth -= 1;
                    } else {
                        atomic_depth -= 1;
                    }
                    if atomic_depth == 0 && case_depth == 0 {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            self.advance()?;
        }

        Ok(())
    }

    /// Whether the current keyword is a column label rather than a keyword: Postgres accepts any
    /// keyword, even a reserved one like `end` or `case`, after `AS` and after a `.`, e.g.
    /// `SELECT t.end AS case FROM t`.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17655
    pub(super) fn at_label(&self) -> bool {
        matches!(self.look_back(), Some(SyntaxKind::AS_KW | SyntaxKind::DOT))
    }

    /// Whether the current `CASE` opens a `CASE` expression rather than being a column label:
    /// after `AS` or a `.`, see [`Splitter::at_label`], and without `AS` after an operand, e.g.
    /// `select x case`, as no expression follows an operand.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17259
    fn opens_case(&self) -> bool {
        !self.at_label()
            && !self
                .prev_non_trivia(self.current_pos)
                .is_some_and(|prev| self.ends_operand(prev))
    }

    /// Whether the `(` at the current token opens a query in parentheses rather than a list of
    /// names, e.g. the columns of `INSERT INTO t (...)` or the options of `EXPLAIN (...)`:
    /// `SELECT`, `TABLE` and `WITH` are reserved, a `(` can't start a name, and a name `values`
    /// isn't followed by `(`. Looks at most two tokens ahead.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12827
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11986
    pub(crate) fn at_parenthesised_query(&self) -> bool {
        match self.look_ahead() {
            SyntaxKind::SELECT_KW
            | SyntaxKind::TABLE_KW
            | SyntaxKind::WITH_KW
            | SyntaxKind::L_PAREN => true,
            SyntaxKind::VALUES_KW => self.nth(2) == SyntaxKind::L_PAREN,
            _ => false,
        }
    }

    /// Skips a parenthesis, up to its `)`.
    ///
    /// A `(` that no `)` closes before the end of the text, e.g. one being typed in `insert into t
    /// (id) values (1,` above other statements, ends its statement at the first blank line in it
    /// that a statement keyword follows, see [`Splitter::FIRST_KEYWORDS`]. The text after it is
    /// split as on its own. psql would send the rest of the file as one statement, which Postgres
    /// rejects, so no text that parses changes. Only the innermost open `(` counts: a blank line
    /// in a parenthesis that's closed, e.g. in `f((a,\n\nselect b), c`, keeps it whole.
    ///
    /// Cost: per token, a look back over the trivia before it, and at a blank line before a
    /// statement keyword, two binary searches in [`Splitter::unclosed_parens`].
    pub(crate) fn parenthesis(&mut self) -> SplitterResult {
        // Without the `(`, e.g. in half-written SQL, there's no `)` to look for: the next one
        // could be statements away.
        if self.current() != SyntaxKind::L_PAREN {
            return self.expect(SyntaxKind::L_PAREN);
        }
        let open = self.current_pos;
        self.advance()?;

        let mut depth: usize = 1;

        loop {
            if self.at_unclosed_parenthesis_end(open, depth) {
                return Err(ReachedEOFException);
            }
            match self.current() {
                SyntaxKind::L_PAREN => {
                    self.advance()?;
                    depth += 1;
                }
                SyntaxKind::R_PAREN => {
                    self.advance()?;
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {
                    self.advance()?;
                }
            }
        }

        Ok(())
    }

    /// Whether the walk of [`Splitter::parenthesis`] from the `(` at `open`, `depth` parentheses
    /// deep at the current token, ends before it: a statement keyword follows a blank line, and
    /// the innermost open `(` is never closed. The open `(` that are never closed are the
    /// outermost ones, as closing one closes those in it, so that's all `depth` of them.
    fn at_unclosed_parenthesis_end(&self, open: usize, depth: usize) -> bool {
        let Some(next) = self.after_blank_line() else {
            return false;
        };
        if !Self::FIRST_KEYWORDS.contains(&self.kind(next)) {
            return false;
        }
        let unclosed = self.unclosed_parens();
        let open_unclosed = unclosed.partition_point(|&token| token < self.current_pos)
            - unclosed.partition_point(|&token| token < open);
        open_unclosed == depth
    }

    /// The token after the blank line that is the current token or right before it, ignoring
    /// trivia. A blank line is trivia in the first pass and a token in the recovery pass, see
    /// [`Splitter::is_trivia`].
    fn after_blank_line(&self) -> Option<usize> {
        let blank = |idx: usize| {
            self.kind(idx) == SyntaxKind::LINE_ENDING && self.lexed.line_ending_count(idx) >= 2
        };
        if blank(self.current_pos) {
            return (self.current_pos + 1..self.lexed.len()).find(|&idx| !self.is_trivia(idx));
        }
        (0..self.current_pos)
            .rev()
            .take_while(|&idx| self.is_trivia(idx))
            .any(blank)
            .then_some(self.current_pos)
    }

    /// The `(` tokens that no `)` closes before the end of the text, ordered. A `)` after a psql
    /// meta-command or COPY data closes one before it too, though the statement ends at them
    /// anyway: this way whether a `(` is closed depends on the parentheses after it alone, which
    /// [`crate::split_edited`] relies on.
    ///
    /// Cost: computed on first use, one walk back over the tokens with a counter, and a token
    /// index per `(` that's never closed.
    fn unclosed_parens(&self) -> &[usize] {
        self.unclosed_parens.get_or_init(|| {
            // Walking back, a `(` is closed by one of the `)` after it that no `(` between
            // closes.
            let mut closing: usize = 0;
            let mut unclosed = Vec::new();
            for idx in (0..self.lexed.len()).rev() {
                match self.kind(idx) {
                    SyntaxKind::R_PAREN => closing += 1,
                    SyntaxKind::L_PAREN if closing > 0 => closing -= 1,
                    SyntaxKind::L_PAREN => unclosed.push(idx),
                    _ => {}
                }
            }
            unclosed.reverse();
            unclosed
        })
    }

    /// Skips the rest of a statement up to its `;` or the next statement start, see
    /// [`Splitter::statement_start`]. `statement` is the keyword the statement starts with, or
    /// `SCHEMA` for `CREATE SCHEMA`.
    pub(crate) fn unknown(&mut self, statement: SyntaxKind) -> SplitterResult {
        // The statements the rest is in: `statement`, or the statement of `PREPARE p AS` once it
        // starts, and `INSERT` once an `INSERT INTO` is skipped, e.g. in `PREPARE p AS INSERT
        // INTO ...`, whose query may follow.
        let mut within = [statement; 2];
        // Set by CTEs in a statement that takes a query, e.g. `PREPARE p AS WITH ...`: the
        // statement after the CTEs is that query.
        let mut cte_query = false;

        loop {
            match self.current() {
                SyntaxKind::SEMICOLON => {
                    // A semicolon definitively terminates the current statement.
                    // Move by one raw token so callers cannot mistake the first
                    // keyword of the next statement for a clause of this one.
                    self.step()?;
                    break;
                }
                SyntaxKind::LINE_ENDING => {
                    if self.look_back() == Some(SyntaxKind::COMMA) {
                        self.advance()?;
                    } else {
                        break;
                    }
                }
                SyntaxKind::CASE_KW if self.opens_case() => {
                    self.block()?;
                }
                SyntaxKind::L_PAREN => {
                    let parenthesised_query = self.at_parenthesised_query();
                    // The query after CTEs in parentheses, e.g. `WITH c AS (...) (SELECT ...)`,
                    // rather than the query of a CTE after `AS [[NOT] MATERIALIZED]`: like a
                    // query keyword, it ends the CTEs.
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12868
                    if parenthesised_query
                        && !matches!(
                            self.look_back(),
                            Some(SyntaxKind::AS_KW | SyntaxKind::MATERIALIZED_KW)
                        )
                    {
                        cte_query = false;
                    }
                    // The query of `INSERT INTO t (SELECT ...)` in parentheses, rather than the
                    // column list.
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12269
                    let query = within.contains(&SyntaxKind::INSERT_KW) && parenthesised_query;
                    self.parenthesis()?;
                    if query {
                        within = within.map(Self::insert_query);
                    }
                }
                // Only `BEGIN ATOMIC` opens a block in SQL, and only in a routine, see
                // [`Splitter::in_create_routine`]. Elsewhere `BEGIN` starts a transaction, or is a
                // name, as `begin` is an unreserved keyword, e.g. the column in `SELECT begin i`.
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8859
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11211
                SyntaxKind::BEGIN_KW
                    if self.look_ahead() == SyntaxKind::ATOMIC_KW && self.in_create_routine() =>
                {
                    self.block()?;
                }
                kind => {
                    if let Some(start) = self.statement_start(&within) {
                        let prev = self.look_back();
                        // An `AS` that is a name, e.g. the label of `SELECT x AS as` or the
                        // column of `x.as`, comes before no query: an INSERT, UPDATE or DELETE
                        // after it is a column label, as in `SELECT t.as insert INTO u`, or starts
                        // a statement, which the parser decides, see [`crate::split`].
                        let after_as_name = prev == Some(SyntaxKind::AS_KW)
                            && matches!(
                                kind,
                                SyntaxKind::INSERT_KW
                                    | SyntaxKind::UPDATE_KW
                                    | SyntaxKind::DELETE_KW
                            )
                            && self.after_name_keyword();
                        let continues = !after_as_name && start.continues_after(prev, cte_query);
                        // A keyword of the `after` lists can also be a name that ends a finished
                        // statement, like the cursor in `MOVE also`, the column in `... ORDER BY
                        // after` or the setting's value in `SET geqo = on`, so the keyword after
                        // it starts a statement. A `,` or the `)` of CTEs never ends one. Where
                        // blank lines cut, a statement can start before the blank line it follows,
                        // so the name can end a statement even if the text before it doesn't
                        // parse, like the column label `do` of `f do` after `select` and a blank
                        // line: the keyword after it is held back like one after an unfinished
                        // statement, and [`crate::split`] decides with Postgres' parser whether it
                        // starts a statement. Elsewhere such a statement is one, as psql sends
                        // it, e.g. a MERGE with an `INSERT INTO` after its `THEN`.
                        if continues && self.after_name_keyword() {
                            match self.statement_parses(self.current_pos) {
                                Some(true) => break,
                                Some(false) if self.blank_line_is_boundary => {
                                    self.unfinished_keywords.push(self.current_pos);
                                    self.held_start = Some(self.current_pos);
                                    if !self.hold_back.holds(false) {
                                        break;
                                    }
                                }
                                Some(false) | None => {}
                            }
                        }
                        if !continues {
                            // Noted either way: [`crate::split`] decides with Postgres' parser
                            // whether it starts a statement after all. A keyword that needs an
                            // operand can also be a name that ends a finished statement, like the
                            // column label `when` in `select d when`, so it may start a statement.
                            let (operand, may_start) = if self.at_operand() {
                                let after_name = self.after_name_keyword();
                                (!(after_name && self.after_finished_statement()), after_name)
                            } else if self.after_unfinished_statement() {
                                let finishes = self.finishes_unfinished_statement();
                                (finishes, !finishes)
                            } else {
                                break;
                            };
                            if operand {
                                self.operand_keywords.push(self.current_pos);
                            } else {
                                self.unfinished_keywords.push(self.current_pos);
                            }
                            if may_start {
                                self.held_start = Some(self.current_pos);
                            }
                            if !self.hold_back.holds(operand) {
                                break;
                            }
                            // Held back, it's a name, so it doesn't start the query of an
                            // `INSERT INTO` or after CTEs: in `select - insert into t select`,
                            // the second `select` starts a statement.
                            self.advance()?;
                            continue;
                        }
                        if kind == SyntaxKind::WITH_KW {
                            cte_query = true;
                        } else if start.query {
                            cte_query = false;
                        }
                        // The statement of `PREPARE p AS` starts, so the rest is in it, where an
                        // `AS` comes before a column label, see [`Splitter::statement_start`].
                        if within.contains(&SyntaxKind::PREPARE_KW) {
                            within = [kind; 2];
                        }
                        if kind == SyntaxKind::INSERT_KW && self.look_ahead() == SyntaxKind::INTO_KW
                        {
                            within[1] = SyntaxKind::INSERT_KW;
                        }
                    }
                    // The query after CTEs as `TABLE name` or `VALUES (...)`, e.g. `CREATE VIEW v
                    // AS WITH c AS (...) TABLE c`, ends the CTEs like a query keyword. Between the
                    // CTEs, `TABLE` is reserved and a column `values` of `SEARCH` or `CYCLE` isn't
                    // followed by `(`.
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12969
                    if cte_query
                        && (kind == SyntaxKind::TABLE_KW
                            || (kind == SyntaxKind::VALUES_KW
                                && self.look_ahead() == SyntaxKind::L_PAREN))
                    {
                        cte_query = false;
                    }
                    // The query of `INSERT INTO` starts at its first `SELECT`, `WITH`, `VALUES`,
                    // `DEFAULT VALUES` or `TABLE` before the relation, `TABLE [ONLY] name`, unless
                    // that keyword is a name after a `.`, e.g. `INSERT INTO s.table`. The rest is
                    // in that query, where a statement keyword after a finished statement starts
                    // one.
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12269
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12970
                    if within.contains(&SyntaxKind::INSERT_KW)
                        && match kind {
                            SyntaxKind::SELECT_KW
                            | SyntaxKind::WITH_KW
                            | SyntaxKind::VALUES_KW
                            | SyntaxKind::DEFAULT_KW => true,
                            SyntaxKind::TABLE_KW => {
                                let next = self.look_ahead();
                                next == SyntaxKind::ONLY_KW || is_col_id(next)
                            }
                            _ => false,
                        }
                        && !self.at_label()
                    {
                        within = within.map(Self::insert_query);
                        if kind == SyntaxKind::WITH_KW {
                            cte_query = true;
                        }
                    }
                    self.advance()?;
                }
            }
        }
        Ok(())
    }

    /// The statement the rest is in once the query of an `INSERT INTO` starts, for each of the
    /// statements of [`Splitter::unknown`]: a `SELECT` rather than the `INSERT`.
    fn insert_query(statement: SyntaxKind) -> SyntaxKind {
        if statement == SyntaxKind::INSERT_KW {
            SyntaxKind::SELECT_KW
        } else {
            statement
        }
    }
}
