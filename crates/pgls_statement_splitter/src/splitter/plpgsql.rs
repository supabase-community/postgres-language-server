//! Splits a PL/pgSQL body, see [`PlpgsqlSplit::new`], following PL/pgSQL's grammar:
//! https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y
//!
//! The blocks, branches and loops that are open are a stack, not a recursion, so a deeply nested
//! body can't overflow the stack.

use pgls_lexer::{KeywordCategory, Lexed, PlpgsqlKeyword, SyntaxKind};
use pgls_text_size::{TextRange, TextSize};

use super::{HoldBack, NEEDS_OPERAND, Splitter};
use crate::plpgsql::{
    PlpgsqlDeclaration, PlpgsqlDeclarationKind, PlpgsqlPiece, PlpgsqlPieceKind, PlpgsqlSplit,
    PlpgsqlStatementKind, PlpgsqlTarget, PlpgsqlToken,
};

/// The most blocks, branches and loops open at once. Bison stops PL/pgSQL's parser at 10,000
/// states on its stack, several per level, so a body that compiles nests less deeply. Beyond it,
/// a block, branch or loop is read as a statement on its own.
const NESTING_DEPTH_MAX: usize = 10_000;

/// The most tokens of the target of an assignment, with its fields and subscripts, see
/// [`PlpgsqlSplitter::assignment_at`].
const ASSIGNMENT_TARGET_TOKENS_MAX: usize = 256;

/// The keywords that only start a PL/pgSQL statement at the start of a line, see
/// [`PlpgsqlSplitter::recovers_at`]. `IF` also starts `IF [NOT] EXISTS` in SQL.
const STATEMENT_KEYWORDS: &[PlpgsqlKeyword] = &[
    PlpgsqlKeyword::Return,
    PlpgsqlKeyword::Raise,
    PlpgsqlKeyword::Perform,
    PlpgsqlKeyword::If,
    PlpgsqlKeyword::Elsif,
    PlpgsqlKeyword::While,
    PlpgsqlKeyword::Foreach,
    PlpgsqlKeyword::Exit,
    PlpgsqlKeyword::Continue,
    PlpgsqlKeyword::Assert,
    PlpgsqlKeyword::Open,
    PlpgsqlKeyword::Close,
    PlpgsqlKeyword::Get,
];

/// The keywords of blocks, branches and loops that no SQL statement or expression has outside of
/// parentheses and `CASE`, see [`PlpgsqlSplitter::recovers_at`]. `WHEN` only where a `CASE` or
/// an exception handler can take it.
const SECTION_KEYWORDS: &[PlpgsqlKeyword] = &[
    PlpgsqlKeyword::Declare,
    PlpgsqlKeyword::Begin,
    PlpgsqlKeyword::Exception,
    PlpgsqlKeyword::Else,
    PlpgsqlKeyword::Loop,
    PlpgsqlKeyword::End,
];

/// What ends a SQL construct, besides `;` and the end of the body, see
/// [`PlpgsqlSplitter::construct`].
#[derive(Debug, Clone, Copy)]
enum Until {
    Token(SyntaxKind),
    /// A PL/pgSQL keyword, which PL/pgSQL's scanner returns as one also in SQL.
    Keyword(PlpgsqlKeyword),
}

/// A block, branch or loop that is open.
#[derive(Debug, Clone, Copy)]
struct Open {
    piece: usize,
    kind: OpenKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    Block(Section),
    If,
    Case,
    Loop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Declare,
    Body,
    Exception,
}

pub(crate) struct PlpgsqlSplitter<'a> {
    /// Moves over the tokens, skipping trivia.
    p: Splitter<'a>,
    text: &'a str,
    pieces: Vec<PlpgsqlPiece>,
    declarations: Vec<PlpgsqlDeclaration>,
    targets: Vec<PlpgsqlTarget>,
    /// Innermost last.
    open: Vec<Open>,
    /// The PL/pgSQL keyword of each token, see [`Self::scan_keyword`].
    keywords: Vec<Option<PlpgsqlKeyword>>,
}

impl<'a> PlpgsqlSplitter<'a> {
    pub(crate) fn new(lexed: &'a Lexed<'a>, text: &'a str) -> Self {
        let mut splitter = Self {
            p: Splitter::new(lexed, false, HoldBack::Nothing, None),
            text,
            pieces: Vec::new(),
            declarations: Vec::new(),
            targets: Vec::new(),
            open: Vec::new(),
            keywords: Vec::new(),
        };
        splitter.keywords = (0..lexed.len())
            .map(|index| splitter.scan_keyword(index))
            .collect();
        splitter
    }

    pub(crate) fn split(mut self) -> PlpgsqlSplit {
        self.skip_trivia();
        self.skip_psql_input();
        self.options();
        self.skip_psql_input();
        while !self.at_eof() {
            let before = self.p.current_pos;
            match self.open.last().map(|open| open.kind) {
                Some(OpenKind::Block(Section::Declare)) => self.declaration_item(),
                _ => self.statement_item(),
            }
            if self.p.current_pos == before {
                // A token that nothing reads, like a stray `)`.
                self.bump();
            }
            self.skip_psql_input();
        }
        while let Some(open) = self.open.pop() {
            self.finish(open.piece);
        }
        debug_assert!(
            self.pieces
                .iter()
                .all(|piece| usize::from(piece.range.end()) <= self.text.len()),
            "the pieces are in the body"
        );
        let tokens = (0..self.p.lexed.len())
            .filter(|&index| {
                !matches!(
                    self.p.lexed.kind(index),
                    SyntaxKind::SPACE
                        | SyntaxKind::TAB
                        | SyntaxKind::VERTICAL_TAB
                        | SyntaxKind::FORM_FEED
                        | SyntaxKind::LINE_ENDING
                        | SyntaxKind::EOF
                )
            })
            .map(|index| PlpgsqlToken {
                kind: self.p.lexed.kind(index),
                range: self.p.lexed.range(index),
            })
            .collect();
        PlpgsqlSplit {
            pieces: self.pieces,
            declarations: self.declarations,
            targets: self.targets,
            tokens,
        }
    }

    /// `comp_options`: `#option dump`, `#print_strict_params on` and `#variable_conflict ...`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L381
    fn options(&mut self) {
        while self.p.current() == SyntaxKind::POUND {
            let piece = self.push(PlpgsqlPieceKind::Option, None);
            self.bump();
            for _ in 0..2 {
                if self.is_word(self.p.current_pos) {
                    self.bump();
                }
            }
            self.finish(piece);
        }
    }

    /// An item of `decl_stmts`, or the `BEGIN` after them.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L484
    fn declaration_item(&mut self) {
        if self.at(PlpgsqlKeyword::Begin) {
            self.keyword(PlpgsqlKeyword::Begin, None);
            self.set_section(Section::Body);
        } else if self.at(PlpgsqlKeyword::Declare) {
            self.keyword(PlpgsqlKeyword::Declare, None);
        } else if self.at(PlpgsqlKeyword::End) || self.at(PlpgsqlKeyword::Exception) {
            // A block without `BEGIN`.
            self.set_section(Section::Body);
            self.statement_item();
        } else if self.at_label() {
            self.label();
        } else if self.is_word(self.p.current_pos) {
            self.declaration();
        } else {
            self.bump();
        }
    }

    /// `decl_statement`: a variable, an alias or a cursor, up to its `;`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L506
    fn declaration(&mut self) {
        let piece = self.push(PlpgsqlPieceKind::Declaration(usize::MAX), None);
        let name = self.current_range();
        self.bump();
        let mut declaration =
            PlpgsqlDeclaration::new(PlpgsqlDeclarationKind::Variable, piece, name);
        declaration.constant = self.eat(PlpgsqlKeyword::Constant);
        if self.eat(PlpgsqlKeyword::Alias) {
            declaration.kind = PlpgsqlDeclarationKind::Alias;
            self.eat(PlpgsqlKeyword::For);
            declaration.alias_for = self.skip_until(&[]);
        } else if self.at(PlpgsqlKeyword::Cursor)
            || self.at(PlpgsqlKeyword::No)
            || self.at(PlpgsqlKeyword::Scroll)
        {
            // `opt_scrollable K_CURSOR decl_cursor_args decl_is_for decl_cursor_query`
            declaration.kind = PlpgsqlDeclarationKind::Cursor;
            let no = self.eat(PlpgsqlKeyword::No);
            if self.eat(PlpgsqlKeyword::Scroll) {
                declaration.scroll = Some(!no);
            }
            self.eat(PlpgsqlKeyword::Cursor);
            if self.p.current() == SyntaxKind::L_PAREN {
                declaration.arguments = Some(self.cursor_arguments(piece));
            }
            if !self.eat(PlpgsqlKeyword::Is) {
                self.eat(PlpgsqlKeyword::For);
            }
            self.construct(PlpgsqlPieceKind::Query, piece, &[]);
        } else {
            self.data_type(false, &mut declaration);
            if self.eat(PlpgsqlKeyword::Collate) {
                let start = self.p.current_pos;
                self.skip_name();
                declaration.collation = self
                    .last_token()
                    .filter(|&last| last >= start)
                    .map(|last| self.range_between(start, last));
            }
            if self.at(PlpgsqlKeyword::Not) && self.nth_is(1, PlpgsqlKeyword::Null) {
                self.bump();
                self.bump();
                declaration.not_null = true;
            }
            if self.p.eat(SyntaxKind::EQ).is_ok_and(|eaten| eaten)
                || self
                    .p
                    .eat(SyntaxKind::COLON_EQUALS)
                    .is_ok_and(|eaten| eaten)
                || self.eat(PlpgsqlKeyword::Default)
            {
                declaration.has_default = true;
                self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
            }
        }
        self.eat_semicolon();
        let index = self.declarations.len();
        self.declarations.push(declaration);
        if let Some(piece) = self.pieces.get_mut(piece) {
            piece.kind = PlpgsqlPieceKind::Declaration(index);
        }
        self.finish(piece);
    }

    /// `decl_cursor_args`: `(name type, ...)`, at the `(`. Returns their range, up to the `)`
    /// or the last token of the arguments without it.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L599
    fn cursor_arguments(&mut self, piece: usize) -> TextRange {
        let start = self.p.current_pos;
        self.bump();
        while self.is_word(self.p.current_pos) {
            let name = self.current_range();
            self.bump();
            let mut argument =
                PlpgsqlDeclaration::new(PlpgsqlDeclarationKind::CursorArgument, piece, name);
            self.data_type(true, &mut argument);
            self.declarations.push(argument);
            if !self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
                break;
            }
        }
        self.p.eat(SyntaxKind::R_PAREN).ok();
        let last = self.last_token().unwrap_or(start);
        self.range_between(start, last)
    }

    /// The type of a declaration, as `read_datatype` reads it: up to a `;`, `COLLATE`, `NOT`, a
    /// default, and in a cursor's arguments a `,` or `)`, outside of parentheses. It also ends
    /// before a keyword that ends a `DECLARE` section, which no type name is, and, without its
    /// `;`, before the next declaration, see [`Self::declaration_at`]. Sets the `data_type` and
    /// `percent_type` of `declaration`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2867
    fn data_type(&mut self, argument: bool, declaration: &mut PlpgsqlDeclaration) {
        let start = self.p.current_pos;
        let mut last = None;
        let mut depth = 0usize;
        while !self.at_eof() {
            let kind = self.p.current();
            let ends = match kind {
                SyntaxKind::SEMICOLON | SyntaxKind::EQ | SyntaxKind::COLON_EQUALS => true,
                SyntaxKind::COMMA | SyntaxKind::R_PAREN if argument && depth == 0 => true,
                _ => {
                    matches!(
                        self.keyword_of(self.p.current_pos),
                        Some(
                            PlpgsqlKeyword::Collate
                                | PlpgsqlKeyword::Not
                                | PlpgsqlKeyword::Default
                                | PlpgsqlKeyword::Begin
                                | PlpgsqlKeyword::Declare
                                | PlpgsqlKeyword::End
                        )
                    ) || (depth == 0
                        && last.is_some()
                        && self.starts_line(self.p.current_pos)
                        && self.declaration_at(self.p.current_pos))
                }
            };
            if ends {
                break;
            }
            match kind {
                SyntaxKind::L_PAREN => depth += 1,
                SyntaxKind::R_PAREN => depth = depth.saturating_sub(1),
                SyntaxKind::PERCENT
                    if self.nth_is(1, PlpgsqlKeyword::Type)
                        || self.nth_is(1, PlpgsqlKeyword::Rowtype) =>
                {
                    declaration.percent_type = Some(self.p.lexed.range(self.next_index(1)));
                }
                _ => {}
            }
            last = Some(self.p.current_pos);
            self.bump();
        }
        declaration.data_type = last.map(|last| self.range_between(start, last));
    }

    /// An item of `proc_sect`: a statement, or a keyword that continues or ends the block,
    /// branch or loop it is in. A keyword that the innermost one can't take closes the
    /// unfinished ones in it, up to one that can.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L834
    fn statement_item(&mut self) {
        if self.p.current() == SyntaxKind::SEMICOLON {
            self.bump();
        } else if self.at(PlpgsqlKeyword::End) {
            self.end();
        } else if self.at(PlpgsqlKeyword::Exception)
            && self.close_until(|kind| kind == OpenKind::Block(Section::Body))
        {
            self.keyword(PlpgsqlKeyword::Exception, None);
            self.set_section(Section::Exception);
        } else if self.at(PlpgsqlKeyword::When)
            && self.close_until(|kind| {
                matches!(kind, OpenKind::Case | OpenKind::Block(Section::Exception))
            })
        {
            // `case_when` and `proc_exception`.
            // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1265
            // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2372
            let in_case = self
                .open
                .last()
                .is_some_and(|open| open.kind == OpenKind::Case);
            self.keyword(PlpgsqlKeyword::When, None);
            let parent = self.innermost();
            let kind = if in_case {
                PlpgsqlPieceKind::Expression
            } else {
                PlpgsqlPieceKind::Condition
            };
            self.construct_then(kind, parent);
        } else if (self.at(PlpgsqlKeyword::Elsif) || self.at(PlpgsqlKeyword::Elsif))
            && self.close_until(|kind| kind == OpenKind::If)
        {
            self.keyword(PlpgsqlKeyword::Elsif, None);
            let parent = self.innermost();
            self.construct_then(PlpgsqlPieceKind::Expression, parent);
        } else if self.at(PlpgsqlKeyword::Else)
            && self.close_until(|kind| matches!(kind, OpenKind::If | OpenKind::Case))
        {
            self.keyword(PlpgsqlKeyword::Else, None);
        } else {
            self.statement();
        }
    }

    /// `END [IF | LOOP | CASE] [label] ;`, which ends the innermost block, `IF`, loop or `CASE`
    /// it names, and the unfinished ones in it.
    fn end(&mut self) {
        let ends = if self.nth_is(1, PlpgsqlKeyword::If) {
            OpenKind::If
        } else if self.nth_is(1, PlpgsqlKeyword::Loop) {
            OpenKind::Loop
        } else if self.nth_is(1, PlpgsqlKeyword::Case) {
            OpenKind::Case
        } else {
            OpenKind::Block(Section::Body)
        };
        let closes = self.close_until(|kind| match ends {
            OpenKind::Block(_) => matches!(kind, OpenKind::Block(_)),
            _ => kind == ends,
        });
        let piece = self.push(PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::End), None);
        self.bump();
        if !matches!(ends, OpenKind::Block(_)) {
            self.bump();
        }
        // `opt_label`, before the `;` or at the end of the body.
        if self.is_word(self.p.current_pos)
            && matches!(self.nth(1), SyntaxKind::SEMICOLON | SyntaxKind::EOF)
        {
            self.bump();
        }
        self.eat_semicolon();
        self.finish(piece);
        if closes && let Some(open) = self.open.pop() {
            self.finish(open.piece);
        }
    }

    /// A statement of `proc_stmt`, by its first token.
    fn statement(&mut self) {
        if self.at_label() {
            self.label();
            return;
        }
        if self.assignment_at(
            self.p.current_pos,
            &[SyntaxKind::COLON_EQUALS, SyntaxKind::EQ],
        ) {
            self.assignment();
            return;
        }
        let kind = self
            .keyword_of(self.p.current_pos)
            .and_then(PlpgsqlStatementKind::starting_with);
        match kind {
            Some(PlpgsqlStatementKind::Block) => self.block(),
            Some(PlpgsqlStatementKind::If) => self.if_statement(),
            Some(PlpgsqlStatementKind::Case) => self.case_statement(),
            Some(kind @ (PlpgsqlStatementKind::Loop | PlpgsqlStatementKind::While)) => {
                self.loop_statement(kind);
            }
            Some(PlpgsqlStatementKind::For) => self.for_statement(),
            Some(PlpgsqlStatementKind::Foreach) => self.foreach_statement(),
            Some(PlpgsqlStatementKind::Exit | PlpgsqlStatementKind::Continue) => {
                self.exit_statement();
            }
            Some(PlpgsqlStatementKind::Return) => self.return_statement(),
            Some(PlpgsqlStatementKind::Raise) => self.raise_statement(),
            Some(PlpgsqlStatementKind::Assert) => self.assert_statement(),
            Some(PlpgsqlStatementKind::Perform) => {
                let piece = self.start_statement(PlpgsqlStatementKind::Perform);
                self.bump();
                self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
                self.end_statement(piece);
            }
            Some(PlpgsqlStatementKind::Call) => {
                let piece = self.start_statement(PlpgsqlStatementKind::Call);
                self.construct(PlpgsqlPieceKind::Query, piece, &[]);
                self.end_statement(piece);
            }
            Some(PlpgsqlStatementKind::DynExecute) => self.execute_statement(),
            Some(PlpgsqlStatementKind::Open) => self.open_statement(),
            Some(kind @ (PlpgsqlStatementKind::Fetch | PlpgsqlStatementKind::Move)) => {
                self.fetch_statement(kind);
            }
            Some(PlpgsqlStatementKind::GetDiagnostics) => self.get_diagnostics_statement(),
            Some(
                kind @ (PlpgsqlStatementKind::Close
                | PlpgsqlStatementKind::Null
                | PlpgsqlStatementKind::Commit
                | PlpgsqlStatementKind::Rollback),
            ) => self.skipped_statement(kind),
            Some(
                PlpgsqlStatementKind::Assign
                | PlpgsqlStatementKind::ExecSql
                | PlpgsqlStatementKind::ReturnNext
                | PlpgsqlStatementKind::ReturnQuery,
            )
            | None => self.sql_statement(),
        }
    }

    /// A statement of `kind` without SQL in it, up to its `;`.
    fn skipped_statement(&mut self, kind: PlpgsqlStatementKind) {
        let piece = self.start_statement(kind);
        self.skip_until(&[]);
        self.end_statement(piece);
    }

    /// `pl_block`, at its `DECLARE` or `BEGIN`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L425
    fn block(&mut self) {
        let piece = self.push(
            PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block),
            None,
        );
        let section = if self.at(PlpgsqlKeyword::Declare) {
            Section::Declare
        } else {
            Section::Body
        };
        self.open(piece, OpenKind::Block(section));
        let keyword = match section {
            Section::Declare => PlpgsqlKeyword::Declare,
            _ => PlpgsqlKeyword::Begin,
        };
        self.keyword(keyword, Some(piece));
    }

    /// `stmt_if`, up to its `THEN`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1190
    fn if_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::If);
        self.bump();
        self.construct_then(PlpgsqlPieceKind::Expression, piece);
        self.open(piece, OpenKind::If);
    }

    /// `stmt_case`, up to its first `WHEN`: the expression of a `CASE` with one.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1234
    fn case_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Case);
        self.bump();
        if !self.at(PlpgsqlKeyword::When) {
            self.construct(
                PlpgsqlPieceKind::Expression,
                piece,
                &[Until::Keyword(PlpgsqlKeyword::When)],
            );
        }
        self.open(piece, OpenKind::Case);
    }

    /// `stmt_loop` and `stmt_while`, up to their `LOOP`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1295
    fn loop_statement(&mut self, kind: PlpgsqlStatementKind) {
        let piece = self.start_statement(kind);
        if kind == PlpgsqlStatementKind::While {
            self.bump();
            self.construct(
                PlpgsqlPieceKind::Expression,
                piece,
                &[Until::Keyword(PlpgsqlKeyword::Loop)],
            );
        }
        self.open_loop(piece);
    }

    /// `stmt_for`, up to its `LOOP`. `FOR i IN [REVERSE] a .. b [BY c]` declares `i`; a query,
    /// a cursor or `EXECUTE` assigns its variables.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1332
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1366
    fn for_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::For);
        self.bump();
        let variable = self.current_range();
        self.target_until(piece, &[PlpgsqlKeyword::In, PlpgsqlKeyword::Loop]);
        if !self.eat(PlpgsqlKeyword::In) {
            self.open_loop(piece);
            return;
        }
        if self.eat(PlpgsqlKeyword::Execute) {
            self.dynamic_query(piece, &[Until::Keyword(PlpgsqlKeyword::Loop)]);
        } else {
            self.eat(PlpgsqlKeyword::Reverse);
            let first = self.construct(
                PlpgsqlPieceKind::Query,
                piece,
                &[
                    Until::Token(SyntaxKind::DOT_DOT),
                    Until::Keyword(PlpgsqlKeyword::Loop),
                ],
            );
            if self.p.current() == SyntaxKind::DOT_DOT {
                if let Some(piece) = first.and_then(|first| self.pieces.get_mut(first)) {
                    piece.kind = PlpgsqlPieceKind::Expression;
                }
                self.bump();
                self.construct(
                    PlpgsqlPieceKind::Expression,
                    piece,
                    &[
                        Until::Keyword(PlpgsqlKeyword::Loop),
                        Until::Keyword(PlpgsqlKeyword::By),
                    ],
                );
                if self.eat(PlpgsqlKeyword::By) {
                    self.construct(
                        PlpgsqlPieceKind::Expression,
                        piece,
                        &[Until::Keyword(PlpgsqlKeyword::Loop)],
                    );
                }
                self.declarations.push(PlpgsqlDeclaration::new(
                    PlpgsqlDeclarationKind::LoopVariable,
                    piece,
                    variable,
                ));
            }
        }
        self.open_loop(piece);
    }

    /// `stmt_foreach_a`: `FOREACH target [SLICE n] IN ARRAY expression LOOP`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1673
    fn foreach_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Foreach);
        self.bump();
        self.target_until(
            piece,
            &[
                PlpgsqlKeyword::Slice,
                PlpgsqlKeyword::In,
                PlpgsqlKeyword::Loop,
            ],
        );
        if self.eat(PlpgsqlKeyword::Slice) {
            self.bump();
        }
        self.eat(PlpgsqlKeyword::In);
        self.eat(PlpgsqlKeyword::Array);
        self.construct(
            PlpgsqlPieceKind::Expression,
            piece,
            &[Until::Keyword(PlpgsqlKeyword::Loop)],
        );
        self.open_loop(piece);
    }

    /// `stmt_exit`: `EXIT` or `CONTINUE`, a label and `WHEN condition`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1721
    fn exit_statement(&mut self) {
        let kind = if self.at(PlpgsqlKeyword::Exit) {
            PlpgsqlStatementKind::Exit
        } else {
            PlpgsqlStatementKind::Continue
        };
        let piece = self.start_statement(kind);
        self.bump();
        if self.is_word(self.p.current_pos)
            && !self.at(PlpgsqlKeyword::When)
            && (matches!(self.nth(1), SyntaxKind::SEMICOLON | SyntaxKind::EOF)
                || self.nth_is(1, PlpgsqlKeyword::When))
        {
            self.bump();
        }
        if self.eat(PlpgsqlKeyword::When) {
            self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
        }
        self.end_statement(piece);
    }

    /// `stmt_return`: `RETURN [expression]`, `RETURN NEXT expression` and `RETURN QUERY`, with a
    /// query or `EXECUTE`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1784
    fn return_statement(&mut self) {
        let kind = if self.nth_is(1, PlpgsqlKeyword::Next) {
            PlpgsqlStatementKind::ReturnNext
        } else if self.nth_is(1, PlpgsqlKeyword::Query) {
            PlpgsqlStatementKind::ReturnQuery
        } else {
            PlpgsqlStatementKind::Return
        };
        let piece = self.start_statement(kind);
        self.bump();
        match kind {
            PlpgsqlStatementKind::ReturnQuery => {
                self.bump();
                if self.eat(PlpgsqlKeyword::Execute) {
                    self.dynamic_query(piece, &[]);
                } else {
                    self.construct(PlpgsqlPieceKind::Query, piece, &[]);
                }
            }
            _ => {
                if kind == PlpgsqlStatementKind::ReturnNext {
                    self.bump();
                }
                self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
            }
        }
        self.end_statement(piece);
    }

    /// `stmt_raise`: a level, a condition or a format with its arguments, and `USING` options.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1810
    fn raise_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Raise);
        self.bump();
        self.skip_until(&[
            Until::Token(SyntaxKind::COMMA),
            Until::Keyword(PlpgsqlKeyword::Using),
        ]);
        let comma = [
            Until::Token(SyntaxKind::COMMA),
            Until::Keyword(PlpgsqlKeyword::Using),
        ];
        while self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
            self.construct(PlpgsqlPieceKind::Expression, piece, &comma);
        }
        if self.eat(PlpgsqlKeyword::Using) {
            // `read_raise_options`: `option = expression, ...`.
            while self.is_word(self.p.current_pos) {
                self.bump();
                if matches!(self.p.current(), SyntaxKind::EQ | SyntaxKind::COLON_EQUALS) {
                    self.bump();
                }
                self.construct(
                    PlpgsqlPieceKind::Expression,
                    piece,
                    &[Until::Token(SyntaxKind::COMMA)],
                );
                if !self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
                    break;
                }
            }
        }
        self.end_statement(piece);
    }

    /// `stmt_assert`: `ASSERT condition [, message]`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1956
    fn assert_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Assert);
        self.bump();
        self.construct(
            PlpgsqlPieceKind::Expression,
            piece,
            &[Until::Token(SyntaxKind::COMMA)],
        );
        if self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
            self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
        }
        self.end_statement(piece);
    }

    /// `stmt_getdiag`: `GET [CURRENT | STACKED] DIAGNOSTICS target = item, ...`.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1013
    fn get_diagnostics_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::GetDiagnostics);
        self.bump();
        if !self.eat(PlpgsqlKeyword::Current) {
            self.eat(PlpgsqlKeyword::Stacked);
        }
        self.eat(PlpgsqlKeyword::Diagnostics);
        while self.target(piece).is_some() {
            if !matches!(self.p.current(), SyntaxKind::EQ | SyntaxKind::COLON_EQUALS) {
                break;
            }
            self.bump();
            if self.is_word(self.p.current_pos) {
                self.bump();
            }
            if !self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
                break;
            }
        }
        self.skip_until(&[]);
        self.end_statement(piece);
    }

    /// `stmt_dynexecute`: `EXECUTE expression`, with `INTO` and `USING` in either order.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2034
    fn execute_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::DynExecute);
        self.bump();
        let into = [
            Until::Keyword(PlpgsqlKeyword::Into),
            Until::Keyword(PlpgsqlKeyword::Using),
        ];
        self.construct(PlpgsqlPieceKind::Expression, piece, &into);
        loop {
            if self.eat(PlpgsqlKeyword::Into) {
                self.eat(PlpgsqlKeyword::Strict);
                self.target(piece);
            } else if self.eat(PlpgsqlKeyword::Using) {
                let until = [
                    Until::Token(SyntaxKind::COMMA),
                    Until::Keyword(PlpgsqlKeyword::Into),
                ];
                self.construct(PlpgsqlPieceKind::Expression, piece, &until);
                while self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
                    self.construct(PlpgsqlPieceKind::Expression, piece, &until);
                }
            } else {
                break;
            }
        }
        self.end_statement(piece);
    }

    /// `stmt_fetch` and `stmt_move`: `FETCH [direction] [FROM | IN] cursor INTO target` and
    /// `MOVE [direction] [FROM | IN] cursor`. The count of a direction, like the `2` of
    /// `RELATIVE 2` or `FORWARD 2`, is an expression up to the `FROM` or `IN`, which
    /// `read_fetch_direction` also reads when no keyword comes before it.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3197
    fn fetch_statement(&mut self, kind: PlpgsqlStatementKind) {
        let piece = self.start_statement(kind);
        self.bump();
        let from = [
            Until::Keyword(PlpgsqlKeyword::From),
            Until::Keyword(PlpgsqlKeyword::In),
        ];
        let count = match self.keyword_of(self.p.current_pos) {
            Some(PlpgsqlKeyword::Absolute | PlpgsqlKeyword::Relative) => {
                self.bump();
                true
            }
            // `complete_direction`: `FORWARD [count | ALL]`.
            Some(PlpgsqlKeyword::Forward | PlpgsqlKeyword::Backward) => {
                self.bump();
                !matches!(
                    self.keyword_of(self.p.current_pos),
                    Some(PlpgsqlKeyword::From | PlpgsqlKeyword::In | PlpgsqlKeyword::All)
                )
            }
            Some(
                PlpgsqlKeyword::Next
                | PlpgsqlKeyword::Prior
                | PlpgsqlKeyword::First
                | PlpgsqlKeyword::Last
                | PlpgsqlKeyword::All
                | PlpgsqlKeyword::From
                | PlpgsqlKeyword::In,
            ) => false,
            // A count before `FROM` or `IN`, or else the cursor.
            _ => {
                let start = self.p.current_pos;
                self.skip_until(&from);
                let count = from.iter().any(|from| self.is(self.p.current_pos, *from));
                self.p.current_pos = start;
                count
            }
        };
        if count {
            self.construct(PlpgsqlPieceKind::Expression, piece, &from);
        }
        if self
            .skip_until(&[Until::Keyword(PlpgsqlKeyword::Into)])
            .is_some()
            && self.eat(PlpgsqlKeyword::Into)
        {
            self.target(piece);
        }
        self.end_statement(piece);
    }

    /// `stmt_open`: `OPEN cursor [[NO] SCROLL] FOR query`, `FOR EXECUTE`, or the arguments of a
    /// bound cursor, which PL/pgSQL rewrites.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2100
    fn open_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Open);
        self.bump();
        if self.is_word(self.p.current_pos) {
            self.bump();
        }
        self.eat(PlpgsqlKeyword::No);
        self.eat(PlpgsqlKeyword::Scroll);
        if self.eat(PlpgsqlKeyword::For) {
            if self.eat(PlpgsqlKeyword::Execute) {
                self.dynamic_query(piece, &[]);
            } else {
                self.construct(PlpgsqlPieceKind::Query, piece, &[]);
            }
        } else {
            self.skip_until(&[]);
        }
        self.end_statement(piece);
    }

    /// The expression of a dynamic query after `EXECUTE`, and the ones after `USING`, up to one
    /// of `until` or a `;`.
    fn dynamic_query(&mut self, piece: usize, until: &[Until]) {
        let mut with_using = until.to_vec();
        with_using.push(Until::Keyword(PlpgsqlKeyword::Using));
        self.construct(PlpgsqlPieceKind::Expression, piece, &with_using);
        if self.eat(PlpgsqlKeyword::Using) {
            let mut with_comma = until.to_vec();
            with_comma.push(Until::Token(SyntaxKind::COMMA));
            self.construct(PlpgsqlPieceKind::Expression, piece, &with_comma);
            while self.p.eat(SyntaxKind::COMMA).is_ok_and(|eaten| eaten) {
                self.construct(PlpgsqlPieceKind::Expression, piece, &with_comma);
            }
        }
    }

    /// `stmt_assign`: `target := expression`, where the target can have fields and subscripts.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L972
    fn assignment(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::Assign);
        let target = self.push(PlpgsqlPieceKind::Target, Some(piece));
        let mut depth = 0usize;
        while !self.at_eof() {
            match self.p.current() {
                SyntaxKind::COLON_EQUALS | SyntaxKind::EQ if depth == 0 => break,
                SyntaxKind::SEMICOLON => break,
                SyntaxKind::L_BRACK => depth += 1,
                SyntaxKind::R_BRACK => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.bump();
        }
        self.finish(target);
        self.bump();
        self.construct(PlpgsqlPieceKind::Expression, piece, &[]);
        self.end_statement(piece);
    }

    /// `stmt_execsql`, as `make_execsql_stmt` reads it: up to a `;` outside of parentheses and,
    /// in `CREATE FUNCTION` and `CREATE PROCEDURE`, of `BEGIN ... END` and `CASE ... END`. An
    /// `INTO` that doesn't follow `INSERT` or `MERGE`, and not in `IMPORT`, is PL/pgSQL's: its
    /// variables are a [`PlpgsqlPieceKind::Target`] in the query.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3028
    fn sql_statement(&mut self) {
        let piece = self.start_statement(PlpgsqlStatementKind::ExecSql);
        let query = self.push(PlpgsqlPieceKind::Query, Some(piece));
        let first = self.p.current_pos;
        let import = self.at(PlpgsqlKeyword::Import);
        // `make_execsql_stmt` compares these names as text too.
        let routine = self.word_at(self.p.current_pos, "create")
            && (self.nth_is_word(1, "function")
                || self.nth_is_word(1, "procedure")
                || (self.nth_is(1, PlpgsqlKeyword::Or)
                    && self.nth_is_word(2, "replace")
                    && (self.nth_is_word(3, "function") || self.nth_is_word(3, "procedure"))));
        let (mut parentheses, mut begins, mut cases) = (0usize, 0usize, 0usize);
        let mut last = None;
        let mut previous = None;
        while !self.at_eof() {
            let index = self.p.current_pos;
            let kind = self.p.current();
            if kind == SyntaxKind::SEMICOLON && parentheses == 0 && begins == 0 {
                break;
            }
            if !routine
                && parentheses == 0
                && cases == 0
                && last.is_some()
                && self.recovers_at(index)
            {
                break;
            }
            if self.at(PlpgsqlKeyword::Into)
                && !matches!(
                    previous,
                    Some(PlpgsqlKeyword::Insert | PlpgsqlKeyword::Merge)
                )
                && !import
            {
                previous = self.keyword_of(index);
                self.bump();
                self.eat(PlpgsqlKeyword::Strict);
                self.target(query);
                last = self.last_token();
                continue;
            }
            match kind {
                SyntaxKind::L_PAREN => parentheses += 1,
                SyntaxKind::R_PAREN => parentheses = parentheses.saturating_sub(1),
                _ if parentheses > 0 => {}
                _ if self.at(PlpgsqlKeyword::Begin) || self.at(PlpgsqlKeyword::Case) => {
                    if routine {
                        begins += 1;
                    } else {
                        cases += 1;
                    }
                }
                _ if self.at(PlpgsqlKeyword::End) => {
                    if routine {
                        begins = begins.saturating_sub(1);
                    } else {
                        cases = cases.saturating_sub(1);
                    }
                }
                _ => {}
            }
            last = Some(index);
            previous = self.keyword_of(index);
            self.bump();
        }
        self.finish_at(query, first, last);
        self.end_statement(piece);
    }

    /// The variables of `INTO`, `FETCH ... INTO`, `FOR` and `FOREACH`: names, with fields, after
    /// each other with `,`. `read_into_target`:
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
    fn target(&mut self, parent: usize) -> Option<usize> {
        if !self.is_target(self.p.current_pos) {
            return None;
        }
        let target = self.push(PlpgsqlPieceKind::Target, Some(parent));
        let mut first = self.p.current_pos;
        loop {
            self.bump();
            if self.p.current() == SyntaxKind::DOT && self.is_target(self.next_index(1)) {
                self.bump();
                continue;
            }
            if let Some(last) = self.last_token() {
                self.targets.push(PlpgsqlTarget {
                    piece: target,
                    name: self.range_between(first, last),
                });
            }
            if self.p.current() == SyntaxKind::COMMA && self.is_target(self.next_index(1)) {
                self.bump();
                first = self.p.current_pos;
                continue;
            }
            break;
        }
        self.finish(target);
        Some(target)
    }

    /// The variables of `FOR` and `FOREACH`, up to one of `keywords`.
    fn target_until(&mut self, parent: usize, keywords: &[PlpgsqlKeyword]) {
        if keywords.iter().any(|keyword| self.at(*keyword)) {
            return;
        }
        let target = self.push(PlpgsqlPieceKind::Target, Some(parent));
        while !self.at_eof()
            && self.p.current() != SyntaxKind::SEMICOLON
            && !keywords.iter().any(|keyword| self.at(*keyword))
        {
            self.bump();
        }
        self.finish(target);
    }

    /// Reads SQL up to one of `until` outside of parentheses and brackets, a `;` or the end of
    /// the body, as `read_sql_construct` does, or up to where [`Self::recovers_at`] ends it. The
    /// SQL is a piece of `kind` in `parent`, also when it is empty, unless it follows a word
    /// without a space, where a cursor types the word, like in `RETURN;`. Returns its index.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2756
    fn construct(
        &mut self,
        kind: PlpgsqlPieceKind,
        parent: usize,
        until: &[Until],
    ) -> Option<usize> {
        let first = self.p.current_pos;
        let (mut depth, mut cases) = (0usize, 0usize);
        let mut last = None;
        while !self.at_eof() {
            let index = self.p.current_pos;
            let current = self.p.current();
            if current == SyntaxKind::SEMICOLON
                || (depth == 0 && until.iter().any(|until| self.is(index, *until)))
            {
                break;
            }
            if depth == 0 && cases == 0 && self.recovers_at(index) {
                break;
            }
            match current {
                SyntaxKind::L_PAREN | SyntaxKind::L_BRACK => depth += 1,
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACK => depth = depth.saturating_sub(1),
                _ if self.at(PlpgsqlKeyword::Case) => cases += 1,
                _ if self.at(PlpgsqlKeyword::End) => cases = cases.saturating_sub(1),
                _ => {}
            }
            last = Some(index);
            self.bump();
        }
        if last.is_none() {
            let previous = self.p.prev_non_trivia(first);
            let after = previous.map_or(TextSize::from(0), |previous| {
                self.p.lexed.range(previous).end()
            });
            let before = self.p.lexed.range(first).start();
            // After the space after a word: a cursor right after it types the word.
            let start = match previous {
                Some(previous) if self.is_word(previous) => {
                    if after == before {
                        return None;
                    }
                    let space = self
                        .text
                        .get(usize::from(after)..)
                        .and_then(|rest| rest.chars().next())
                        .map_or(0, char::len_utf8);
                    after + TextSize::try_from(space).unwrap_or_default()
                }
                _ => after,
            };
            let piece = self.push(kind, Some(parent));
            if let Some(piece) = self.pieces.get_mut(piece) {
                piece.range = TextRange::empty(start.min(before));
                piece.next_token = before;
            }
            return Some(piece);
        }
        let piece = self.push(kind, Some(parent));
        self.finish_at(piece, first, last);
        Some(piece)
    }

    /// Like [`Self::construct`] up to `THEN`, and the `THEN`.
    fn construct_then(&mut self, kind: PlpgsqlPieceKind, parent: usize) {
        self.construct(kind, parent, &[Until::Keyword(PlpgsqlKeyword::Then)]);
        if self.at(PlpgsqlKeyword::Then) {
            self.keyword(PlpgsqlKeyword::Then, Some(parent));
        }
    }

    /// Skips tokens without SQL in them up to one of `until` or a `;`, ending early where
    /// [`Self::recovers_at`] does. Returns their range.
    fn skip_until(&mut self, until: &[Until]) -> Option<TextRange> {
        let first = self.p.current_pos;
        let mut last = None;
        let mut depth = 0usize;
        while !self.at_eof() {
            let index = self.p.current_pos;
            let current = self.p.current();
            if current == SyntaxKind::SEMICOLON
                || (depth == 0
                    && (until.iter().any(|until| self.is(index, *until))
                        || (last.is_some() && self.recovers_at(index))))
            {
                break;
            }
            match current {
                SyntaxKind::L_PAREN | SyntaxKind::L_BRACK => depth += 1,
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACK => depth = depth.saturating_sub(1),
                _ => {}
            }
            last = Some(index);
            self.bump();
        }
        last.map(|last| self.range_between(first, last))
    }

    /// Whether a statement that misses its `;`, or the SQL in it, ends before the token at
    /// `index`: whether it starts a line, outside of parentheses and SQL `CASE` expressions (the
    /// callers check those), and can only start a PL/pgSQL statement or section, see
    /// [`STATEMENT_KEYWORDS`] and [`SECTION_KEYWORDS`], or is an assignment with `:=`, see
    /// [`Self::assignment_at`]. `IF` followed by `EXISTS` or `NOT EXISTS` is SQL's, and so is
    /// `WHEN` where no PL/pgSQL `CASE` or exception handler is open, or followed by `MATCHED` or
    /// `NOT MATCHED`, like in `MERGE`. After a `,`, a `(` or a keyword that needs an operand, like
    /// `SELECT` or `SET`, a token that isn't a reserved keyword is a name in the statement, like
    /// `close` in `select a,` and `close` on the next line. After an operator, like `where id =`
    /// and `return` on the next line, the statement is unfinished.
    ///
    /// This is the recovery for a body while it is typed. A body that compiles has its `;`s and
    /// keywords, and none of these tokens is SQL where they are. In a `DECLARE` section, the
    /// next declaration ends one without its `;`, see [`Self::declaration_at`].
    fn recovers_at(&self, index: usize) -> bool {
        if !self.starts_line(index) {
            return false;
        }
        let continues = self.p.lexed.kind(index).keyword_category()
            != Some(KeywordCategory::Reserved)
            && self.p.prev_non_trivia(index).is_some_and(|previous| {
                let kind = self.p.lexed.kind(previous);
                NEEDS_OPERAND.contains(&kind)
                    && !matches!(kind, SyntaxKind::OPERATOR | SyntaxKind::COLON_EQUALS)
            });
        if continues {
            return false;
        }
        let keyword = self.keyword_of(index);
        let next = self.next_after(index);
        if keyword == Some(PlpgsqlKeyword::If) {
            return !(self.word_at(next, "exists")
                || (self.keyword_at(next, PlpgsqlKeyword::Not)
                    && self.word_at(self.next_after(next), "exists")));
        }
        if keyword == Some(PlpgsqlKeyword::When) {
            return self.open.iter().any(|open| {
                matches!(
                    open.kind,
                    OpenKind::Case | OpenKind::Block(Section::Exception)
                )
            }) && !self.word_at(next, "matched")
                && !self.keyword_at(next, PlpgsqlKeyword::Not);
        }
        keyword.is_some_and(|keyword| {
            STATEMENT_KEYWORDS.contains(&keyword) || SECTION_KEYWORDS.contains(&keyword)
        }) || self.assignment_at(index, &[SyntaxKind::COLON_EQUALS])
            || self.declaration_at(index)
    }

    /// Whether a declaration starts at `index` in a `DECLARE` section: a name, followed by a name
    /// or a keyword that can name a type, and then no word on the same line, like `name text`
    /// and a `;`, a default or a new line. A reserved keyword or one that only names functions,
    /// like the `WHERE` or `JOIN` after an alias, can't name a type, and a word after it on the
    /// same line, like in `at time zone`, continues an expression.
    fn declaration_at(&self, index: usize) -> bool {
        let is_name = |kind: SyntaxKind, category: &[KeywordCategory]| {
            kind == SyntaxKind::IDENT
                || kind
                    .keyword_category()
                    .is_some_and(|kind| category.contains(&kind))
        };
        let data_type = self.next_after(index);
        let after = self.next_after(data_type);
        self.open
            .last()
            .is_some_and(|open| open.kind == OpenKind::Block(Section::Declare))
            && is_name(self.p.lexed.kind(index), &[KeywordCategory::Unreserved])
            && is_name(
                self.p.lexed.kind(data_type),
                &[KeywordCategory::Unreserved, KeywordCategory::ColName],
            )
            && (!self.is_word(after) || self.starts_line(after))
    }

    /// Whether a statement at `index` is an assignment: a name or `$n`, with fields and
    /// subscripts, followed by one of `operators`. No SQL statement starts like that. A target
    /// longer than [`ASSIGNMENT_TARGET_TOKENS_MAX`] isn't one.
    fn assignment_at(&self, index: usize, operators: &[SyntaxKind]) -> bool {
        if !self.is_target(index) {
            return false;
        }
        let mut index = self.next_after(index);
        let mut depth = 0usize;
        for _ in 0..ASSIGNMENT_TARGET_TOKENS_MAX {
            match self.p.lexed.kind(index) {
                kind if depth == 0 && operators.contains(&kind) => return true,
                SyntaxKind::DOT if depth == 0 && self.is_word(self.next_after(index)) => {
                    index = self.next_after(self.next_after(index));
                }
                SyntaxKind::L_BRACK => {
                    depth += 1;
                    index = self.next_after(index);
                }
                SyntaxKind::R_BRACK if depth > 0 => {
                    depth -= 1;
                    index = self.next_after(index);
                }
                SyntaxKind::SEMICOLON | SyntaxKind::EOF => return false,
                _ if depth > 0 => index = self.next_after(index),
                _ => return false,
            }
        }
        tracing::debug!(
            "plpgsql splitter: no assignment target of more than {ASSIGNMENT_TARGET_TOKENS_MAX} \
             tokens"
        );
        false
    }

    /// `<<label>>`.
    fn label(&mut self) {
        let piece = self.push(PlpgsqlPieceKind::Label, None);
        self.bump();
        if self.is_word(self.p.current_pos) {
            self.bump();
        }
        if self.p.current() == SyntaxKind::OPERATOR && self.current_text() == ">>" {
            self.bump();
        }
        self.finish(piece);
    }

    fn at_label(&self) -> bool {
        self.p.current() == SyntaxKind::OPERATOR && self.current_text() == "<<"
    }

    fn start_statement(&mut self, kind: PlpgsqlStatementKind) -> usize {
        self.push(PlpgsqlPieceKind::Statement(kind), None)
    }

    /// Eats the `;` of the statement at `piece` and ends it.
    fn end_statement(&mut self, piece: usize) {
        self.eat_semicolon();
        self.finish(piece);
    }

    /// Opens the loop at `piece` after its `LOOP`.
    fn open_loop(&mut self, piece: usize) {
        if self.at(PlpgsqlKeyword::Loop) {
            self.keyword(PlpgsqlKeyword::Loop, Some(piece));
        }
        self.open(piece, OpenKind::Loop);
    }

    fn open(&mut self, piece: usize, kind: OpenKind) {
        if self.open.len() >= NESTING_DEPTH_MAX {
            tracing::debug!(
                "plpgsql splitter: a body nests more than {NESTING_DEPTH_MAX} blocks, branches \
                 and loops"
            );
            self.finish(piece);
            return;
        }
        self.open.push(Open { piece, kind });
    }

    /// Closes the blocks, branches and loops in the innermost one of `kind`, which stays open.
    /// `false` if none is open.
    fn close_until(&mut self, kind: impl Fn(OpenKind) -> bool) -> bool {
        let Some(depth) = self.open.iter().rposition(|open| kind(open.kind)) else {
            return false;
        };
        while self.open.len() > depth + 1 {
            if let Some(open) = self.open.pop() {
                self.finish(open.piece);
            }
        }
        true
    }

    fn set_section(&mut self, section: Section) {
        if let Some(open) = self.open.last_mut()
            && let OpenKind::Block(current) = &mut open.kind
        {
            *current = section;
        }
    }

    /// The piece of the innermost block, branch or loop.
    fn innermost(&self) -> usize {
        self.open.last().map_or(0, |open| open.piece)
    }

    /// The keyword at the current token, in `parent` or else in the innermost block, branch or
    /// loop.
    fn keyword(&mut self, keyword: PlpgsqlKeyword, parent: Option<usize>) {
        let piece = self.push(PlpgsqlPieceKind::Keyword(keyword), parent);
        self.bump();
        self.finish(piece);
    }

    /// Adds a piece of `kind` that starts at the current token, in `parent` or else in the
    /// innermost block, branch or loop.
    fn push(&mut self, kind: PlpgsqlPieceKind, parent: Option<usize>) -> usize {
        let start = self.current_range().start();
        let parent = parent.or_else(|| self.open.last().map(|open| open.piece));
        let index = self.pieces.len();
        debug_assert!(
            parent.is_none_or(|parent| parent < index),
            "a parent comes before its pieces"
        );
        self.pieces.push(PlpgsqlPiece {
            range: TextRange::empty(start),
            next_token: start,
            kind,
            parent,
        });
        index
    }

    /// Ends `piece` at the last token read.
    fn finish(&mut self, piece: usize) {
        let end = self
            .last_token()
            .map_or(TextSize::from(0), |last| self.p.lexed.range(last).end());
        let next_token = self.current_range().start();
        if let Some(piece) = self.pieces.get_mut(piece) {
            piece.range = TextRange::new(piece.range.start(), end.max(piece.range.start()));
            piece.next_token = next_token;
        }
    }

    /// Ends `piece` at the tokens from `first` to `last`, or empty at `first`.
    fn finish_at(&mut self, piece: usize, first: usize, last: Option<usize>) {
        let range = last.map_or_else(
            || TextRange::empty(self.p.lexed.range(first).start()),
            |last| self.range_between(first, last),
        );
        let next_token = self.current_range().start();
        if let Some(piece) = self.pieces.get_mut(piece) {
            piece.range = range;
            piece.next_token = next_token;
        }
    }

    /// The last token read, if any.
    fn last_token(&self) -> Option<usize> {
        self.p.prev_non_trivia(self.p.current_pos)
    }

    fn range_between(&self, first: usize, last: usize) -> TextRange {
        let start = self.p.lexed.range(first).start();
        TextRange::new(start, self.p.lexed.range(last).end().max(start))
    }

    fn current_range(&self) -> TextRange {
        self.p.lexed.range(self.p.current_pos)
    }

    fn current_text(&self) -> &str {
        self.p.lexed.text(self.p.current_pos)
    }

    fn bump(&mut self) {
        // Only fails at the end of the body, where there is nothing to read.
        let _ = self.p.advance();
    }

    fn eat(&mut self, keyword: PlpgsqlKeyword) -> bool {
        let eaten = self.at(keyword);
        if eaten {
            self.bump();
        }
        eaten
    }

    fn eat_semicolon(&mut self) {
        let _ = self.p.eat(SyntaxKind::SEMICOLON);
    }

    /// Skips a name, with its schema: `name [. name ...]`.
    fn skip_name(&mut self) {
        while self.is_word(self.p.current_pos) {
            self.bump();
            if !(self.p.current() == SyntaxKind::DOT && self.is_word(self.next_index(1))) {
                break;
            }
            self.bump();
        }
    }

    fn at_eof(&self) -> bool {
        self.p.current() == SyntaxKind::EOF
    }

    /// Skips trivia at the start of the body, and psql input, which isn't SQL, see
    /// [`Splitter::current`].
    fn skip_trivia(&mut self) {
        if self.p.is_trivia(self.p.current_pos) {
            self.bump();
        }
    }

    fn skip_psql_input(&mut self) {
        while matches!(
            self.p.lexed.kind(self.p.current_pos),
            SyntaxKind::META_COMMAND | SyntaxKind::COPY_DATA
        ) {
            self.p.skip_psql_input();
            self.skip_trivia();
        }
    }

    fn at(&self, keyword: PlpgsqlKeyword) -> bool {
        self.keyword_at(self.p.current_pos, keyword)
    }

    fn keyword_at(&self, index: usize, keyword: PlpgsqlKeyword) -> bool {
        self.keyword_of(index) == Some(keyword)
    }

    /// The PL/pgSQL keyword at `index`, see [`Self::scan_keyword`].
    fn keyword_of(&self, index: usize) -> Option<PlpgsqlKeyword> {
        self.keywords.get(index).copied().flatten()
    }

    /// The PL/pgSQL keyword that PL/pgSQL's scanner reads at `index`: an unquoted name or SQL
    /// keyword in its lists, a reserved one always, an unreserved one unless a `.` follows it,
    /// which makes it part of a qualified name. Like `tok_is_keyword` does where the grammar
    /// asks for one, this doesn't tell a variable with the name of an unreserved keyword apart
    /// from the keyword.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_scanner.c#L160
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2602
    fn scan_keyword(&self, index: usize) -> Option<PlpgsqlKeyword> {
        if !self.is_word(index) {
            return None;
        }
        let keyword = PlpgsqlKeyword::of(self.p.lexed.text(index))?;
        (keyword.is_reserved() || self.p.lexed.kind(self.next_after(index)) != SyntaxKind::DOT)
            .then_some(keyword)
    }

    /// Whether the token at `index` is the unquoted name or keyword `word`, for the names that
    /// PL/pgSQL compares as text, like the `create` of `CREATE FUNCTION`.
    fn word_at(&self, index: usize, word: &str) -> bool {
        self.is_word(index) && self.p.lexed.text(index).eq_ignore_ascii_case(word)
    }

    /// Whether the token at `index` is a name or a keyword.
    fn is_word(&self, index: usize) -> bool {
        let kind = self.p.lexed.kind(index);
        kind == SyntaxKind::IDENT || kind.is_keyword()
    }

    /// Whether the token at `index` can be a variable of a target.
    fn is_target(&self, index: usize) -> bool {
        self.is_word(index) || self.p.lexed.kind(index) == SyntaxKind::POSITIONAL_PARAM
    }

    fn is(&self, index: usize, until: Until) -> bool {
        match until {
            Until::Token(kind) => self.p.lexed.kind(index) == kind,
            Until::Keyword(keyword) => self.keyword_at(index, keyword),
        }
    }

    fn nth(&self, n: usize) -> SyntaxKind {
        self.p.lexed.kind(self.next_index(n))
    }

    fn nth_is(&self, n: usize, keyword: PlpgsqlKeyword) -> bool {
        self.keyword_at(self.next_index(n), keyword)
    }

    fn nth_is_word(&self, n: usize, word: &str) -> bool {
        self.word_at(self.next_index(n), word)
    }

    /// The index of the `n`th token after the current one, ignoring trivia, or of the `EOF`.
    fn next_index(&self, n: usize) -> usize {
        (0..n).fold(self.p.current_pos, |index, _| self.next_after(index))
    }

    /// The index of the token after the one at `index`, ignoring trivia, or of the `EOF`.
    fn next_after(&self, index: usize) -> usize {
        let last = self.p.lexed.len().saturating_sub(1);
        (index + 1..self.p.lexed.len())
            .find(|&index| !self.p.is_trivia(index))
            .unwrap_or(last)
    }

    /// Whether the token at `index` is the first of its line.
    fn starts_line(&self, index: usize) -> bool {
        let from = self
            .p
            .prev_non_trivia(index)
            .map_or(0, |previous| previous + 1);
        (from..index).any(|index| self.p.lexed.kind(index) == SyntaxKind::LINE_ENDING) || from == 0
    }
}
