//! The pieces of a PL/pgSQL body: its declarations, statements, the SQL in them, and the keywords
//! of its blocks, branches and loops, read from the tokens of [`pgls_lexer`] like PL/pgSQL's own
//! grammar reads them, also while the body is typed and doesn't compile, see [`PlpgsqlSplit`].

pub use pgls_lexer::PlpgsqlKeyword;
use pgls_lexer::{Lexer, SyntaxKind};
use pgls_query::Identifier;
use pgls_query::protobuf::{PLpgSqlFunction, PLpgSqlStmt, p_lpg_sql_datum, p_lpg_sql_stmt::Node};
use pgls_text_size::{TextRange, TextSize};

use crate::splitter::PlpgsqlSplitter;

/// The pieces of a PL/pgSQL body, the value of the string constant that PL/pgSQL compiles, in
/// source order. A piece is part of its `parent`: an expression of its statement, a statement of
/// its block, branch or loop. Ranges are offsets in the body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlpgsqlSplit {
    /// In the order of their start; a piece comes before the pieces in it, and contains them.
    pub pieces: Vec<PlpgsqlPiece>,
    /// The declarations of the `DECLARE` sections, the arguments of cursors and the variables of
    /// integer `FOR` loops, in source order, the arguments of a cursor before the cursor.
    pub declarations: Vec<PlpgsqlDeclaration>,
    /// The variables of the targets of `INTO`, `FETCH ... INTO` and `GET DIAGNOSTICS`, in source
    /// order, see [`PlpgsqlTarget`].
    pub targets: Vec<PlpgsqlTarget>,
    /// The tokens of the body, comments included, without whitespace, in order.
    pub tokens: Vec<PlpgsqlToken>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlToken {
    pub kind: SyntaxKind,
    pub range: TextRange,
}

impl PlpgsqlToken {
    /// Whether it is a name or a keyword, quoted or not.
    pub fn is_word(&self) -> bool {
        self.kind == SyntaxKind::IDENT || self.kind.is_keyword()
    }

    pub fn is_comment(&self) -> bool {
        self.kind == SyntaxKind::COMMENT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlPiece {
    /// From the start of its first token to the end of its last one. A statement includes its
    /// `;`, and a block, branch or loop everything up to its `END ... ;`. An expression with
    /// nothing in it yet, like after `RETURN `, is empty, after the space that follows the token
    /// before it.
    pub range: TextRange,
    /// Where the token after the piece starts, or the end of the body: a cursor between the
    /// piece and that token is where the next token of the piece is typed, see
    /// [`PlpgsqlSplit::piece_at`].
    pub next_token: TextSize,
    pub kind: PlpgsqlPieceKind,
    /// The index of the piece this one is in. `None` for the outermost block, and for compiler
    /// options and labels outside of it.
    pub parent: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlPieceKind {
    /// A compiler option before the body, like `#variable_conflict use_column`.
    Option,
    /// The `<<label>>` of the block or loop after it.
    Label,
    /// A declaration of a `DECLARE` section, up to its `;`, see
    /// [`PlpgsqlSplit::declarations`] at the index. Its default or the query of a cursor is an
    /// [`PlpgsqlPieceKind::Expression`] or [`PlpgsqlPieceKind::Query`] in it.
    Declaration(usize),
    /// A statement, see [`PlpgsqlStatementKind`].
    Statement(PlpgsqlStatementKind),
    /// A keyword of a block, branch or loop: `DECLARE`, `BEGIN`, `EXCEPTION`, `WHEN`, `THEN`,
    /// `ELSIF`, `ELSE`, `LOOP` or `END`. `END` goes up to its `;`, with the `IF`, `LOOP` or
    /// `CASE` and the label after it.
    Keyword(PlpgsqlKeyword),
    /// An expression, which PL/pgSQL reads as `SELECT <expression>`: a condition, the value of
    /// an assignment, a default, the bounds of an integer `FOR` loop, the argument of `RETURN`,
    /// `RAISE` or `EXECUTE`, and what follows `PERFORM`.
    Expression,
    /// A SQL statement: a statement of the body without its `;`, the query of a `FOR` loop over
    /// a query, of `RETURN QUERY`, of `OPEN ... FOR` and of a cursor, and `CALL` or `DO`.
    Query,
    /// The conditions of an exception handler, like `division_by_zero OR sqlstate '22012'`.
    Condition,
    /// The variables that a statement assigns: the target of an assignment, the `INTO` list of
    /// a SQL statement, `EXECUTE` or `FETCH`, and the variables of `FOR` and `FOREACH`.
    Target,
}

/// A statement of a PL/pgSQL body, by its first keyword, see [`proc_stmt`].
///
/// [`proc_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L846
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlStatementKind {
    /// `[DECLARE ...] BEGIN ... [EXCEPTION ...] END`.
    Block,
    Assign,
    If,
    Case,
    Loop,
    While,
    /// `FOR` over integers, a query, a cursor or `EXECUTE`.
    For,
    Foreach,
    Exit,
    Continue,
    Return,
    ReturnNext,
    ReturnQuery,
    Raise,
    Assert,
    /// A SQL statement.
    ExecSql,
    /// `EXECUTE`.
    DynExecute,
    Perform,
    /// `CALL` or `DO`.
    Call,
    GetDiagnostics,
    Open,
    Fetch,
    Move,
    Close,
    Null,
    Commit,
    Rollback,
}

impl PlpgsqlStatementKind {
    /// The kind of the statements that `keyword` starts at the start of a statement
    /// ([`proc_stmt`]). `RETURN` also starts [`Self::ReturnNext`] and [`Self::ReturnQuery`].
    /// `None` for the other keywords: a statement that starts with one is an assignment or SQL.
    ///
    /// [`proc_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L846
    pub fn starting_with(keyword: PlpgsqlKeyword) -> Option<PlpgsqlStatementKind> {
        Some(match keyword {
            PlpgsqlKeyword::Declare | PlpgsqlKeyword::Begin => PlpgsqlStatementKind::Block,
            PlpgsqlKeyword::If => PlpgsqlStatementKind::If,
            PlpgsqlKeyword::Case => PlpgsqlStatementKind::Case,
            PlpgsqlKeyword::Loop => PlpgsqlStatementKind::Loop,
            PlpgsqlKeyword::While => PlpgsqlStatementKind::While,
            PlpgsqlKeyword::For => PlpgsqlStatementKind::For,
            PlpgsqlKeyword::Foreach => PlpgsqlStatementKind::Foreach,
            PlpgsqlKeyword::Exit => PlpgsqlStatementKind::Exit,
            PlpgsqlKeyword::Continue => PlpgsqlStatementKind::Continue,
            PlpgsqlKeyword::Return => PlpgsqlStatementKind::Return,
            PlpgsqlKeyword::Raise => PlpgsqlStatementKind::Raise,
            PlpgsqlKeyword::Assert => PlpgsqlStatementKind::Assert,
            PlpgsqlKeyword::Perform => PlpgsqlStatementKind::Perform,
            PlpgsqlKeyword::Call | PlpgsqlKeyword::Do => PlpgsqlStatementKind::Call,
            PlpgsqlKeyword::Execute => PlpgsqlStatementKind::DynExecute,
            PlpgsqlKeyword::Open => PlpgsqlStatementKind::Open,
            PlpgsqlKeyword::Fetch => PlpgsqlStatementKind::Fetch,
            PlpgsqlKeyword::Move => PlpgsqlStatementKind::Move,
            PlpgsqlKeyword::Get => PlpgsqlStatementKind::GetDiagnostics,
            PlpgsqlKeyword::Close => PlpgsqlStatementKind::Close,
            PlpgsqlKeyword::Null => PlpgsqlStatementKind::Null,
            PlpgsqlKeyword::Commit => PlpgsqlStatementKind::Commit,
            PlpgsqlKeyword::Rollback => PlpgsqlStatementKind::Rollback,
            _ => return None,
        })
    }

    /// The kind of `stmt`, a statement of the tree that libpg_query compiles.
    pub fn of(stmt: &PLpgSqlStmt) -> Option<PlpgsqlStatementKind> {
        Some(match stmt.node.as_ref()? {
            Node::StmtBlock(_) => PlpgsqlStatementKind::Block,
            Node::StmtAssign(_) => PlpgsqlStatementKind::Assign,
            Node::StmtIf(_) => PlpgsqlStatementKind::If,
            Node::StmtCase(_) => PlpgsqlStatementKind::Case,
            Node::StmtLoop(_) => PlpgsqlStatementKind::Loop,
            Node::StmtWhile(_) => PlpgsqlStatementKind::While,
            Node::StmtFori(_) | Node::StmtFors(_) | Node::StmtForc(_) | Node::StmtDynfors(_) => {
                PlpgsqlStatementKind::For
            }
            Node::StmtForeachA(_) => PlpgsqlStatementKind::Foreach,
            Node::StmtExit(stmt) if stmt.is_exit => PlpgsqlStatementKind::Exit,
            Node::StmtExit(_) => PlpgsqlStatementKind::Continue,
            Node::StmtReturn(_) => PlpgsqlStatementKind::Return,
            Node::StmtReturnNext(_) => PlpgsqlStatementKind::ReturnNext,
            Node::StmtReturnQuery(_) => PlpgsqlStatementKind::ReturnQuery,
            Node::StmtRaise(_) => PlpgsqlStatementKind::Raise,
            Node::StmtAssert(_) => PlpgsqlStatementKind::Assert,
            Node::StmtExecsql(_) => PlpgsqlStatementKind::ExecSql,
            Node::StmtDynexecute(_) => PlpgsqlStatementKind::DynExecute,
            Node::StmtGetdiag(_) => PlpgsqlStatementKind::GetDiagnostics,
            Node::StmtOpen(_) => PlpgsqlStatementKind::Open,
            Node::StmtFetch(stmt) if stmt.is_move => PlpgsqlStatementKind::Move,
            Node::StmtFetch(_) => PlpgsqlStatementKind::Fetch,
            Node::StmtClose(_) => PlpgsqlStatementKind::Close,
            Node::StmtPerform(_) => PlpgsqlStatementKind::Perform,
            Node::StmtCall(_) => PlpgsqlStatementKind::Call,
            Node::StmtCommit(_) => PlpgsqlStatementKind::Commit,
            Node::StmtRollback(_) => PlpgsqlStatementKind::Rollback,
        })
    }
}

/// A name that a `DECLARE` section, a cursor or an integer `FOR` loop declares, see
/// [`decl_statement`].
///
/// [`decl_statement`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L506
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlDeclaration {
    pub kind: PlpgsqlDeclarationKind,
    /// The piece that declares it: its [`PlpgsqlPieceKind::Declaration`], the one of the cursor
    /// for an argument, or the `FOR` statement of a loop variable. Its parent is the block.
    pub piece: usize,
    pub name: TextRange,
    /// The type as written, like `int[]` or `users%rowtype`, of a variable or a cursor's
    /// argument.
    pub data_type: Option<TextRange>,
    /// The `TYPE` or `ROWTYPE` after a `%` in the type, like in `users%rowtype` or
    /// `users.id%type[]`.
    pub percent_type: Option<TextRange>,
    /// The name after `ALIAS FOR`.
    pub alias_for: Option<TextRange>,
    /// The name after `COLLATE`, like `"C"` or `pg_catalog."C"`.
    pub collation: Option<TextRange>,
    /// The arguments of a cursor as written, from the `(` to the `)`.
    pub arguments: Option<TextRange>,
    /// `Some(true)` for a cursor declared `SCROLL`, `Some(false)` for `NO SCROLL`.
    pub scroll: Option<bool>,
    pub constant: bool,
    pub not_null: bool,
    /// Whether a variable has a default, after `:=`, `=` or `DEFAULT`.
    pub has_default: bool,
}

impl PlpgsqlDeclaration {
    pub(crate) fn new(kind: PlpgsqlDeclarationKind, piece: usize, name: TextRange) -> Self {
        Self {
            kind,
            piece,
            name,
            data_type: None,
            percent_type: None,
            alias_for: None,
            collation: None,
            arguments: None,
            scroll: None,
            constant: false,
            not_null: false,
            has_default: false,
        }
    }
}

/// A variable of a [`PlpgsqlPieceKind::Target`] of `INTO`, `FETCH ... INTO` or
/// `GET DIAGNOSTICS`, see [`read_into_target`]. A target of more than one variable is a list,
/// like `a, b` in `SELECT 1, 2 INTO a, b`.
///
/// [`read_into_target`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlTarget {
    /// The [`PlpgsqlPieceKind::Target`] it is in.
    pub piece: usize,
    /// The name with its fields, like `r` or `outer.r.f`.
    pub name: TextRange,
}

/// What a word at a cursor in a PL/pgSQL body is, outside of its SQL, see
/// [`PlpgsqlSplit::slot_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlSlot {
    /// The start of a statement: a keyword of [`PlpgsqlStatementKind::starting_with`], the
    /// target of an assignment, or SQL.
    Statement,
    /// The type of a variable of a `DECLARE` section, after its name and `CONSTANT`.
    DataType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlDeclarationKind {
    Variable,
    Alias,
    Cursor,
    CursorArgument,
    /// The variable of an integer `FOR` loop, an `integer` in the loop's body.
    LoopVariable,
}

impl PlpgsqlSplit {
    /// Splits `body`, the text PL/pgSQL compiles, like PL/pgSQL's grammar does ([`pl_gram.y`]):
    /// a statement ends at its `;`, and the SQL in it at the keywords that PL/pgSQL reads after
    /// it, like the `THEN` of an `IF` or the `LOOP` of a `WHILE`, outside of parentheses. Strings,
    /// comments and dollar quotes are single tokens.
    ///
    /// The body doesn't have to compile. Where a `;` or a keyword is missing, like while a
    /// statement is typed, a statement or expression also ends before a token at the start of a
    /// line that can only start a PL/pgSQL statement or section, outside of parentheses and SQL
    /// `CASE` expressions: a keyword like `RETURN`, `RAISE`, `END` or `ELSE`, or a name followed
    /// by `:=`. An `END` closes the innermost `IF`, `LOOP`, `CASE` or block that it ends, and the
    /// unfinished ones in it.
    ///
    /// Takes O(body): one pass over its tokens.
    ///
    /// [`pl_gram.y`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y
    pub fn new(body: &str) -> Self {
        // A body is no psql input, so it holds no COPY data.
        let lexed = Lexer::without_copy_data(body).lex();
        PlpgsqlSplitter::new(&lexed, body).split()
    }

    /// The innermost piece at `offset`: in its range, or in the space after it, before the next
    /// token. Takes O(log pieces + depth).
    pub fn piece_at(&self, offset: TextSize) -> Option<usize> {
        let last = self
            .pieces
            .partition_point(|piece| piece.range.start() <= offset)
            .checked_sub(1)?;
        // The pieces nest, so the one at `offset` is the last that starts before it, or one that
        // it is in.
        std::iter::once(last)
            .chain(self.ancestors(last))
            .find(|&index| {
                self.pieces
                    .get(index)
                    .is_some_and(|piece| offset <= piece.range.end().max(piece.next_token))
            })
    }

    /// The index of the first token that starts at `offset` or after it. Takes O(log tokens).
    pub fn token_index(&self, offset: TextSize) -> usize {
        self.tokens
            .partition_point(|token| token.range.start() < offset)
    }

    /// The token that `offset` is in. Takes O(log tokens).
    pub fn token_at(&self, offset: TextSize) -> Option<&PlpgsqlToken> {
        let index = self
            .tokens
            .partition_point(|token| token.range.end() <= offset);
        self.tokens
            .get(index)
            .filter(|token| token.range.contains(offset))
    }

    /// The statements that `function`, the tree libpg_query compiled from the body, has with a
    /// line, in its order ([`PLpgSqlFunction::statements`]), each with where its line is: the
    /// statement pieces without `NULL;`, which PL/pgSQL drops, and without the outermost block,
    /// unless PL/pgSQL wraps it in a block of its own, on line 0, because it has an exception
    /// handler or a label ([`add_dummy_return`]). A block is on the line of its `BEGIN`.
    ///
    /// [`add_dummy_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
    pub fn tree_statements<'s>(
        &'s self,
        function: &PLpgSqlFunction,
    ) -> impl Iterator<Item = (usize, TextSize)> + 's {
        let wrapped = function
            .action
            .as_ref()
            .is_some_and(|action| action.lineno == 0);
        self.pieces
            .iter()
            .enumerate()
            .filter_map(move |(index, piece)| match piece.kind {
                PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Null) => None,
                PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block) => {
                    let begin = self.pieces.get(index + 1..)?.iter().find(|keyword| {
                        keyword.parent == Some(index)
                            && keyword.kind == PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::Begin)
                    })?;
                    (piece.parent.is_some() || wrapped).then_some((index, begin.range.start()))
                }
                PlpgsqlPieceKind::Statement(_) => Some((index, piece.range.start())),
                _ => None,
            })
    }

    /// The declaration of each variable of `function`, the tree libpg_query compiled from
    /// `body`, by the number of the variable (`dno`), as an index into [`Self::declarations`]:
    /// the `DECLARE` sections in source order with the blocks of `function` that declare
    /// variables, and the declarations of a section with the variables of its block
    /// (`initvarnos`), the arguments of cursors left out. `None` if they don't match, like for
    /// an `ALIAS`, which declares no variable. Takes O(declarations + statements + datums).
    pub fn declarations_by_dno(
        &self,
        body: &str,
        function: &PLpgSqlFunction,
    ) -> Option<Vec<Option<usize>>> {
        let cursor_arguments = function.cursor_arguments();
        let declared = function
            .action
            .iter()
            .chain(function.statements().filter_map(|stmt| match &stmt.node {
                Some(Node::StmtBlock(block)) => Some(block),
                _ => None,
            }))
            .map(|block| {
                block
                    .initvarnos
                    .iter()
                    .copied()
                    .filter(|dno| !cursor_arguments.contains(dno))
                    .collect::<Vec<_>>()
            })
            .filter(|dnos| !dnos.is_empty());

        // The declarations of each `DECLARE` section, with the piece of its block. A section
        // ends before the statements of its block, so its declarations are consecutive.
        let mut sections: Vec<(usize, Vec<usize>)> = Vec::new();
        for (index, declaration) in self.declarations.iter().enumerate() {
            let block = match declaration.kind {
                PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::Cursor => {
                    self.pieces.get(declaration.piece)?.parent?
                }
                PlpgsqlDeclarationKind::Alias => return None,
                PlpgsqlDeclarationKind::CursorArgument | PlpgsqlDeclarationKind::LoopVariable => {
                    continue;
                }
            };
            match sections.last_mut() {
                Some((last, declarations)) if *last == block => declarations.push(index),
                _ => sections.push((block, vec![index])),
            }
        }

        let mut by_dno = vec![None; function.datums.len()];
        let mut sections = sections.into_iter();
        for dnos in declared {
            let (_, section) = sections.next()?;
            if section.len() != dnos.len() {
                return None;
            }
            for (dno, index) in dnos.into_iter().zip(section) {
                let declaration = self.declarations.get(index)?;
                let name =
                    Identifier::new(body.get(std::ops::Range::<usize>::from(declaration.name))?)
                        .name();
                let dno = usize::try_from(dno).ok()?;
                let variable = declaration.kind == PlpgsqlDeclarationKind::Variable
                    && declaration.data_type.is_some();
                let matches = match function.datums.get(dno)?.node.as_ref()? {
                    p_lpg_sql_datum::Node::Var(var) if variable => {
                        var.refname == name
                            && var.cursor_explicit_expr.is_none()
                            && var.default_val.is_some() == declaration.has_default
                    }
                    p_lpg_sql_datum::Node::Var(var) => {
                        declaration.kind == PlpgsqlDeclarationKind::Cursor
                            && var.refname == name
                            && var.cursor_explicit_expr.is_some()
                    }
                    p_lpg_sql_datum::Node::Rec(rec) => {
                        variable
                            && rec.refname == name
                            && rec.default_val.is_some() == declaration.has_default
                    }
                    _ => false,
                };
                if !matches {
                    return None;
                }
                *by_dno.get_mut(dno)? = Some(index);
            }
        }
        sections.next().is_none().then_some(by_dno)
    }

    /// The piece of the body's own block, the outermost one: the first block, after the
    /// compiler options and the label before it. Takes O(options).
    pub fn outermost_block(&self) -> Option<usize> {
        self.pieces.iter().position(|piece| {
            piece.kind == PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block)
        })
    }

    /// The word at `offset`, which it is in or right after, or the empty word that a cursor at
    /// `offset` types between two tokens, with what it is in the body, see [`PlpgsqlSlot`]: the
    /// start of a statement, after a `;` that ends one, or a `BEGIN`, `THEN`, `ELSE` or `LOOP`
    /// before the statements of a block, branch or loop ([`proc_sect`]), or the type of a
    /// variable, after its name ([`decl_statement`]). `None` elsewhere, like in SQL, in a
    /// keyword of a block, branch or loop, or right after a token, like a `;`.
    ///
    /// Takes O(log tokens + log pieces + depth + declarations).
    ///
    /// [`proc_sect`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L834
    /// [`decl_statement`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L506
    pub fn slot_at(&self, offset: TextSize) -> Option<(PlpgsqlSlot, TextRange)> {
        let index = self
            .tokens
            .partition_point(|token| token.range.end() < offset);
        let word = match self.tokens.get(index) {
            Some(token) if token.range.start() < offset => {
                token.is_word().then_some(token.range)?
            }
            // A word typed right before a name or keyword would run into it.
            Some(next) if next.range.start() == offset && next.is_word() => return None,
            _ => TextRange::empty(offset),
        };
        // A keyword of a block, branch or loop, like `END`.
        let first = self
            .pieces
            .partition_point(|piece| piece.range.start() < word.start());
        if self
            .pieces
            .get(first..)?
            .iter()
            .take_while(|piece| piece.range.start() == word.start())
            .any(|piece| matches!(piece.kind, PlpgsqlPieceKind::Keyword(_)))
        {
            return None;
        }
        let before = self.tokens.get(..index)?.iter().rev();
        let mut before = before.filter(|token| !token.is_comment());
        let previous = before.next()?;

        // The innermost piece that the token before the word is in.
        let piece = self.piece_at(previous.range.start()).and_then(|piece| {
            std::iter::once(piece)
                .chain(self.ancestors(piece))
                .find(|&index| {
                    self.pieces
                        .get(index)
                        .is_some_and(|piece| piece.range.contains_range(previous.range))
                })
        });
        let ends_statement = piece.and_then(|index| {
            let piece = self.pieces.get(index)?;
            Some(match piece.kind {
                PlpgsqlPieceKind::Statement(_) => previous.kind == SyntaxKind::SEMICOLON,
                // Not the `END` of the outermost block, after which the body ends.
                PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::End) => {
                    previous.kind == SyntaxKind::SEMICOLON
                        && self
                            .pieces
                            .get(piece.parent?)
                            .is_some_and(|block| block.parent.is_some())
                }
                PlpgsqlPieceKind::Keyword(
                    PlpgsqlKeyword::Begin
                    | PlpgsqlKeyword::Then
                    | PlpgsqlKeyword::Else
                    | PlpgsqlKeyword::Loop,
                ) => true,
                _ => false,
            })
        });
        if ends_statement == Some(true) {
            return Some((PlpgsqlSlot::Statement, word));
        }

        // The type of a variable, after its name or its name and `CONSTANT`.
        let name = before.next();
        let declares = |declaration: &PlpgsqlDeclaration| {
            declaration.kind == PlpgsqlDeclarationKind::Variable
                && (declaration.name == previous.range
                    || declaration.constant
                        && name.is_some_and(|name| declaration.name == name.range))
        };
        self.declarations
            .iter()
            .any(declares)
            .then_some((PlpgsqlSlot::DataType, word))
    }

    /// The pieces that the piece at `index` is in, innermost first.
    pub fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        // A parent comes before its pieces, so this ends.
        std::iter::successors(
            self.pieces.get(index).and_then(|piece| piece.parent),
            |&parent| self.pieces.get(parent).and_then(|piece| piece.parent),
        )
    }
}

#[cfg(test)]
mod tests {
    use pgls_text_size::{TextRange, TextSize};

    use super::{PlpgsqlSlot, PlpgsqlSplit};

    impl PlpgsqlSplit {
        /// Splits `body`, and checks that the split has the tokens of `body` lexed without COPY
        /// data, see [`PlpgsqlSplit::lexer_difference`].
        fn checked(body: &str) -> Self {
            let split = PlpgsqlSplit::new(body);
            assert_eq!(split.lexer_difference(body), None, "{body:?}");
            split
        }

        /// The pieces of `body`, one per line, indented by how deep they are, and then the
        /// declarations.
        fn outline(&self, body: &str) -> String {
            let text = |range: TextRange| {
                body.get(std::ops::Range::<usize>::from(range))
                    .unwrap_or_default()
            };
            let mut outline = String::new();
            for (index, piece) in self.pieces.iter().enumerate() {
                let indent = "  ".repeat(self.ancestors(index).count());
                outline += &format!("{indent}{:?} {:?}\n", piece.kind, text(piece.range));
            }
            for declaration in &self.declarations {
                outline += &format!(
                    "{:?} {:?} in {}: type {:?}, alias for {:?}{}{}\n",
                    declaration.kind,
                    text(declaration.name),
                    declaration.piece,
                    declaration.data_type.map(text),
                    declaration.alias_for.map(text),
                    if declaration.constant {
                        ", constant"
                    } else {
                        ""
                    },
                    if declaration.not_null {
                        ", not null"
                    } else {
                        ""
                    },
                );
                if let Some(collation) = declaration.collation {
                    outline += &format!("  collate {:?}\n", text(collation));
                }
                if let Some(arguments) = declaration.arguments {
                    outline += &format!("  arguments {:?}\n", text(arguments));
                }
                if let Some(scroll) = declaration.scroll {
                    outline += &format!("  scroll {scroll}\n");
                }
                if declaration.has_default {
                    outline += "  default\n";
                }
            }
            outline
        }

        /// The text of the piece at the `|` in `body`, and its kind.
        fn at_cursor(body: &str) -> Option<String> {
            let at = TextSize::try_from(body.find('|')?).ok()?;
            let body = body.replace('|', "");
            let split = PlpgsqlSplit::checked(&body);
            let piece = split.pieces.get(split.piece_at(at)?)?;
            Some(format!(
                "{:?} {:?}",
                piece.kind,
                body.get(std::ops::Range::<usize>::from(piece.range))?
            ))
        }

        /// The slot at the `|` in `body`, and the text of its word.
        fn slot_at_cursor(body: &str) -> Option<(PlpgsqlSlot, String)> {
            let at = TextSize::try_from(body.find('|')?).ok()?;
            let body = body.replace('|', "");
            let (slot, word) = PlpgsqlSplit::checked(&body).slot_at(at)?;
            Some((
                slot,
                body.get(std::ops::Range::<usize>::from(word))?.to_owned(),
            ))
        }
    }

    #[test]
    fn a_meta_command_can_be_the_first_token() {
        for start in [
            "\n\\echo x\n",
            "\\echo x\n",
            "\n#print_strict_params on\n\\echo x\n",
        ] {
            let body = format!("{start}declare v int; begin perf| end");
            assert_eq!(
                PlpgsqlSplit::slot_at_cursor(&body),
                Some((PlpgsqlSlot::Statement, "perf".to_owned())),
                "{start:?}"
            );
        }
    }

    #[test]
    fn finds_the_starts_of_statements_and_the_types_of_declarations() {
        let in_block = |statements: &str| {
            PlpgsqlSplit::slot_at_cursor(&format!(
                "begin\n  if x then\n    {statements}\n  end if;\nend"
            ))
        };
        let statement = |word: &str| Some((PlpgsqlSlot::Statement, word.to_owned()));
        assert_eq!(in_block("rai|"), statement("rai"));
        assert_eq!(in_block("|"), statement(""));
        assert_eq!(in_block("perform 1;\n    ret|"), statement("ret"));
        assert_eq!(in_block("perform 1; |"), statement(""));
        assert_eq!(in_block("null;\n    | ;"), statement(""));
        assert_eq!(
            PlpgsqlSplit::slot_at_cursor("begin\n  begin\n    null;\n  end;\n  |\nend"),
            statement("")
        );
        assert_eq!(
            PlpgsqlSplit::slot_at_cursor("begin\n  loop\n    exi|\n  end loop;\nend"),
            statement("exi")
        );
        assert_eq!(
            PlpgsqlSplit::slot_at_cursor("begin\n  null;\nexception when others then\n  rai|\nend"),
            statement("rai")
        );
        // Not in an expression or SQL, right after or before a token, in a keyword of a block,
        // after the outermost block or in a comment.
        for statements in [
            "perform rai|;",
            "perform 1;|",
            "|null;",
            "select 1 from t where |",
            "-- rai|",
        ] {
            assert_eq!(in_block(statements), None, "{statements}");
        }
        assert_eq!(PlpgsqlSplit::slot_at_cursor("begin\n  null;\ne|nd"), None);
        assert_eq!(PlpgsqlSplit::slot_at_cursor("begin\nend; |"), None);

        let declaration = |declaration: &str| {
            PlpgsqlSplit::slot_at_cursor(&format!("declare\n  {declaration}\nbegin\nend"))
        };
        let data_type = |word: &str| Some((PlpgsqlSlot::DataType, word.to_owned()));
        assert_eq!(declaration("x in|;"), data_type("in"));
        assert_eq!(declaration("x in|"), data_type("in"));
        assert_eq!(declaration("x |;"), data_type(""));
        assert_eq!(declaration("x constant |:= 1;"), data_type(""));
        assert_eq!(declaration("x constant in| := 1;"), data_type("in"));
        // Not on the name, after the type, in the default, nor in a cursor's arguments.
        for declaration_text in [
            "x| int;",
            "x int |;",
            "x int := |;",
            "c cursor (a |) for select 1;",
            "x alias for |;",
        ] {
            assert_eq!(declaration(declaration_text), None, "{declaration_text}");
        }
    }

    /// A body is no psql input: a `COPY … FROM STDIN` in it reads no data up to the `\.` line in
    /// the string after it, so the statement between them is one.
    #[test]
    fn reads_no_copy_data_in_a_body() {
        let body = "\nbegin\n  perform 1;\n  copy t from stdin;\n  perform 2;\n  raise notice '\n\\.\n';\nend ";
        let split = PlpgsqlSplit::checked(body);
        assert!(
            split
                .pieces
                .iter()
                .any(|piece| body[piece.range].starts_with("perform 2")),
            "{}",
            split.outline(body)
        );
    }

    #[test]
    fn splits_a_body_like_plpgsql() {
        let body = "
#variable_conflict use_column
<<outer>>
declare
  total constant int not null := 0;
  name varchar(10) collate pg_catalog.\"C\" default 'x';
  b alias for $1;
  c no scroll cursor (k int, l text) for select * from t where id = k;
  r record;
begin
  select count(*) into strict total from t where a = (select 1);
  insert into t values (1) returning id into total;
  $1 := -1;
  arr[i + 1].f := 2;
  if total > 0 then
    perform f(total);
  elsif total < 0 then
    raise notice 'neg %', total using hint = 'h', detail := 'd';
  else
    null;
  end if;
  case total when 1, 2 then return next 1; else return query select 1; end case;
  for i in reverse 10 .. 1 by 2 loop exit outer when i > 5; end loop;
  for r in select * from t loop continue; end loop;
  for r in execute 'select ' || x using a, b loop end loop;
  foreach x slice 1 in array arr loop end loop;
  <<inner>> while total < 10 loop total := total + 1; end loop inner;
  get stacked diagnostics m = message_text, d := pg_exception_detail;
  execute 'select 1' into total using 1, 2;
  open c for execute 'select 1';
  fetch next from c into r;
  assert total > 0, 'message';
  call p(1);
  begin
    total := case when total > 0 then 1 else 0 end;
  exception
    when division_by_zero or sqlstate '22012' then
      return 0;
    when others then
      raise;
  end;
  return total;
end outer;";
        insta::assert_snapshot!(PlpgsqlSplit::checked(body).outline(body));
    }

    #[test]
    fn splits_a_body_that_does_not_compile() {
        // `;`s missing before a declaration or statement that starts a line, an unfinished `IF`,
        // loop and `CASE`, and `END LOOP` closing the `IF` in it.
        let body = "
declare
  total int := 0
  name text
  other int
begin
  select * from users where id =
  return total
  x := 1
  y := 
  if total > 0 then
    loop
      if x then
        perform 1
    end loop;
  case x when 1 then
  raise notice 'x', 
end";
        insta::assert_snapshot!(PlpgsqlSplit::checked(body).outline(body));
    }

    #[test]
    fn keeps_sql_that_looks_like_plpgsql_together() {
        // Keywords in strings, comments and dollar quotes, a `CASE`, `MERGE` and `SET` across
        // lines, names after `,`, and `IF NOT EXISTS`.
        let body = "
begin
  select 'a; end; return', $q$ ; begin $q$ /* ; end */ -- ; end
    from t;
  x := case
         when a then 1
         else 2
       end;
  merge into t using s on t.id = s.id
    when matched then update set
      a = 1,
      b := 2
    when not matched then insert values (1);
  select a,
    close
    from prices;
  create table
    if not exists t ();
  create function f() returns int begin atomic
    select 1;
  end;
end";
        insta::assert_snapshot!(PlpgsqlSplit::checked(body).outline(body));
    }

    #[test]
    fn reads_keywords_like_plpgsqls_scanner() {
        // Keywords in any case, `ELSEIF` like `ELSIF`, and an unreserved keyword before a `.`
        // as a name: `close.t` continues the statement before it.
        let body = "
BEGIN
  IF x THEN NULL; ELSEIF y THEN NULL; END IF;
  analyze
    close.t;
  Return 1;
End";
        insta::assert_snapshot!(PlpgsqlSplit::checked(body).outline(body), @r#"
        Statement(Block) "BEGIN\n  IF x THEN NULL; ELSEIF y THEN NULL; END IF;\n  analyze\n    close.t;\n  Return 1;\nEnd"
          Keyword(Begin) "BEGIN"
          Statement(If) "IF x THEN NULL; ELSEIF y THEN NULL; END IF;"
            Expression "x"
            Keyword(Then) "THEN"
            Statement(Null) "NULL;"
            Keyword(Elsif) "ELSEIF"
            Expression "y"
            Keyword(Then) "THEN"
            Statement(Null) "NULL;"
            Keyword(End) "END IF;"
          Statement(ExecSql) "analyze\n    close.t;"
            Query "analyze\n    close.t"
          Statement(Return) "Return 1;"
            Expression "1"
          Keyword(End) "End"
        "#);
    }

    #[test]
    fn finds_the_piece_at_a_cursor() {
        let cases = [
            // In the space after a query, up to its `;`.
            (
                "begin select * from t where id = |; end",
                Some("Query \"select * from t where id =\""),
            ),
            // An expression that isn't typed yet, after the space after a keyword.
            ("begin return |; end", Some("Expression \"\"")),
            ("begin if | then end if; end", Some("Expression \"\"")),
            ("begin x := |\nend", Some("Expression \"\"")),
            // Typing the keyword.
            ("begin return|; end", Some("Statement(Return) \"return;\"")),
            // Between statements, after their `;`.
            (
                "begin x := 1;\n|\n y := 2; end",
                Some("Statement(Assign) \"x := 1;\""),
            ),
            ("begin if x then |", Some("Keyword(Then) \"then\"")),
            // The next assignment without a `;` before it.
            ("begin x := 1\n y := f(|", Some("Expression \"f(\"")),
            ("begin\n  if total > |", Some("Expression \"total >\"")),
            ("|", None),
        ];
        for (body, expected) in cases {
            assert_eq!(
                PlpgsqlSplit::at_cursor(body).as_deref(),
                expected,
                "{body:?}"
            );
        }
    }

    #[test]
    fn finds_targets_and_percent_types() {
        let body = "
declare
  r users%rowtype;
  ids users.id % type[];
  c cursor (k t.id%type) for select k;
  n int;
begin
  select 1, 2 into strict r, outer.n;
  fetch c into n;
  get diagnostics n = row_count;
  insert into t values (1);
end";
        let split = PlpgsqlSplit::checked(body);
        let text = |range: TextRange| &body[std::ops::Range::<usize>::from(range)];
        let targets: Vec<_> = split
            .targets
            .iter()
            .map(|target| (target.piece, text(target.name)))
            .collect();
        let pieces: Vec<_> = split.targets.iter().map(|target| target.piece).collect();
        assert_eq!(
            targets,
            [
                (pieces[0], "r"),
                (pieces[0], "outer.n"),
                (pieces[2], "n"),
                (pieces[3], "n")
            ]
        );
        assert!(pieces[0] != pieces[2] && pieces[2] != pieces[3]);
        let types: Vec<_> = split
            .declarations
            .iter()
            .map(|declaration| {
                (
                    text(declaration.name),
                    declaration.data_type.map(text),
                    declaration.percent_type.map(text),
                )
            })
            .collect();
        assert_eq!(
            types,
            [
                ("r", Some("users%rowtype"), Some("rowtype")),
                ("ids", Some("users.id % type[]"), Some("type")),
                ("k", Some("t.id%type"), Some("type")),
                ("c", None, None),
                ("n", Some("int"), None),
            ]
        );
    }

    #[test]
    fn nests_deeply_without_recursion() {
        let body = format!("begin {} end", "if x then ".repeat(20_000));
        let split = PlpgsqlSplit::checked(&body);
        // The block, `BEGIN`, each `IF` with its condition and `THEN`, and `END`.
        assert_eq!(split.pieces.len(), 2 + 20_000 * 3 + 1);
    }
}
