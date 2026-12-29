//! The body of a PL/pgSQL function or `DO` block, and where the statements, expressions and
//! variables of its parse tree ([`pgls_query::parse_plpgsql`]) are in the statement that holds it.
//!
//! The tree has no offsets: statements and variables have the line they start on, counted from
//! the line of the opening quote of the body at `\n` only ([`plpgsql_location_to_lineno`]), and
//! expressions keep their SQL as text, copied from the body. [`PlpgsqlBody::locate`] pairs the
//! statements and variables of the tree with the statements and declarations that
//! [`PlpgsqlSplit`] splits the body into, in order, by kind and line, and each expression with a
//! piece of its statement or declaration whose text is its query. The text of an expression is
//! the text of the body, except that PL/pgSQL
//!
//! - replaces the `INTO target` of a SQL statement with as many spaces ([`make_execsql_stmt`]),
//! - writes `SELECT` for the `PERFORM` of a `PERFORM` statement ([`stmt_perform`]),
//! - writes the `WHEN` values of a `CASE` with a test expression as `"__Case__Variable_N__" IN
//!   (values)` ([`make_case`]),
//! - and builds the query of the arguments of a cursor from the texts of their values
//!   ([`read_cursor_args`]).
//!
//! The first three are mapped by the [`OffsetMap`] of the expression. The values of the arguments
//! of a cursor are located one by one, each as a `SELECT` of its value, see
//! [`StatementLocation::arguments`].
//!
//! [`plpgsql_location_to_lineno`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_scanner.c#L551
//! [`make_execsql_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3042
//! [`stmt_perform`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1976
//! [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4122
//! [`read_cursor_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3833

use pgls_lexer::SyntaxKind;
use pgls_query::protobuf::{
    CreateFunctionStmt, PLpgSqlDatum, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, PLpgSqlStmtBlock,
    PLpgSqlType, ScanToken, Token, p_lpg_sql_datum, p_lpg_sql_stmt::Node,
};
use pgls_query::{CASE_VARIABLE_PREFIX, Identifier, Whitespace};
use pgls_query::{NodeEnum, PlpgsqlCheckOption};
use pgls_statement_splitter::plpgsql::{
    PlpgsqlDeclarationKind, PlpgsqlKeyword, PlpgsqlPiece, PlpgsqlPieceKind, PlpgsqlSlot,
    PlpgsqlSplit, PlpgsqlStatementKind, PlpgsqlToken,
};
use pgls_text_size::{TextRange, TextSize};

use crate::diagnostics::SyntaxDiagnostic;
use crate::function_body::{
    EmbeddedKind, EmbeddedStatement, Escape, Language, OffsetMap, StringBody, string_body,
    string_constant, tokens,
};
use crate::plpgsql_compile::PlpgsqlCompiled;
use crate::plpgsql_flow::PlpgsqlFlow;

/// The most statements of a tree that [`PlpgsqlBody::locate`] and
/// [`PlpgsqlBody::cursor_arguments`] pair with the body. Postgres stores the number of a
/// statement in 32 bits, and a body of millions of statements takes it minutes to compile, so a
/// tree this large is broken.
const STATEMENTS_MAX: usize = 10_000_000;

/// How many statements and expressions [`PlpgsqlBody::error_range`] parses to find a syntax error
/// of their SQL. PL/pgSQL reports the line of the statement it located last, and the error is in
/// it or in one of the next few expressions of the same statement, like the branches of an `IF`.
const ERROR_PIECES_MAX: usize = 8;

/// The body of a PL/pgSQL function or `DO` block in the text of the statement that holds it,
/// split into its pieces, and what libpg_query's PL/pgSQL compiler makes of it: everything that
/// is read of a body without a catalog, read once per text of the statement, see [`Self::of`].
#[derive(Debug)]
pub struct PlpgsqlBody {
    /// The value of the string constant, which PL/pgSQL compiles.
    value: String,
    /// Where the string constant's text is in the statement.
    range: TextRange,
    /// Maps offsets in `value` to the constant's text, which differ where it escapes characters.
    offsets: OffsetMap,
    /// The pieces and tokens of `value`.
    split: PlpgsqlSplit,
    /// The offset in `value` of the start of each line, line 1 first. PL/pgSQL counts lines at
    /// `\n` only, unlike [`pgls_line_index`], which also breaks them at a lone `\r`.
    line_starts: Vec<TextSize>,
    /// The parse tree of the function, or why libpg_query doesn't compile it.
    compiled: PlpgsqlCompiled,
    /// Where the function's name is in the statement, see [`Self::name`].
    name: Option<TextRange>,
    /// Where each parameter is declared by its name in the statement, see
    /// [`Self::parameter_names`].
    parameter_names: Vec<Option<TextRange>>,
}

/// Where the statements, expressions and variables of a PL/pgSQL function are in the statement
/// that creates it, see [`PlpgsqlBody::locate`].
#[derive(Debug, Clone)]
pub struct PlpgsqlLocations<'f> {
    /// The statements of [`PLpgSqlFunction::statements`], in its order.
    pub statements: Vec<StatementLocation<'f>>,
    /// The variables of [`PLpgSqlFunction::datums`], in its order.
    pub variables: Vec<VariableLocation<'f>>,
    /// The address of each expression of `statements` and `variables`, in ascending order, with
    /// where it is in them, see [`Self::expression`].
    by_address: Vec<(usize, ExpressionIndex)>,
}

/// Where an [`ExpressionLocation`] is in [`PlpgsqlLocations`]: the index of its statement or
/// variable, and its index in that one's expressions.
#[derive(Debug, Clone, Copy)]
enum ExpressionIndex {
    Statement(usize, usize),
    Variable(usize, usize),
}

impl<'f> PlpgsqlLocations<'f> {
    /// The statements and expressions that were found, of the statements and of the variables'
    /// defaults, the statements of constant dynamic SQL and the arguments of cursors, in source
    /// order, each with its expression: for dynamic SQL, the query of its statement, and for an
    /// argument, the arguments of its statement.
    pub fn into_embedded(self) -> Vec<(&'f PLpgSqlExpr, EmbeddedStatement)> {
        let statements = self.statements.into_iter().flat_map(|stmt| {
            let dynamic = stmt.stmt.dynamic_query().map(|query| {
                stmt.dynamic_sql
                    .into_iter()
                    .map(move |statement| (query, statement))
            });
            let arguments = stmt.stmt.cursor_arguments().map(|arguments| {
                stmt.arguments
                    .into_iter()
                    .map(move |argument| (arguments, argument))
            });
            stmt.expressions
                .into_iter()
                .filter_map(|expression| Some((expression.expr, expression.statement?)))
                .chain(dynamic.into_iter().flatten())
                .chain(arguments.into_iter().flatten())
        });
        let variables = self
            .variables
            .into_iter()
            .flat_map(|variable| variable.expressions);
        let mut embedded: Vec<_> = statements
            .chain(
                variables.filter_map(|expression| Some((expression.expr, expression.statement?))),
            )
            .collect();
        embedded.sort_by_key(|(_, stmt)| (stmt.range.start(), stmt.range.end()));
        embedded
    }

    /// The locations of `statements` and `variables`, with the index of their expressions by
    /// address, see [`Self::expression`].
    ///
    /// Cost: O(expressions log expressions).
    fn new(statements: Vec<StatementLocation<'f>>, variables: Vec<VariableLocation<'f>>) -> Self {
        let address =
            |location: &ExpressionLocation<'_>| std::ptr::from_ref(location.expr) as usize;
        let of_statements = statements.iter().enumerate().flat_map(|(i, stmt)| {
            stmt.expressions
                .iter()
                .enumerate()
                .map(move |(j, location)| (address(location), ExpressionIndex::Statement(i, j)))
        });
        let of_variables = variables.iter().enumerate().flat_map(|(i, variable)| {
            variable
                .expressions
                .iter()
                .enumerate()
                .map(move |(j, location)| (address(location), ExpressionIndex::Variable(i, j)))
        });
        let mut by_address: Vec<_> = of_statements.chain(of_variables).collect();
        by_address.sort_unstable_by_key(|(address, _)| *address);
        Self {
            statements,
            variables,
            by_address,
        }
    }

    /// Where `expr`, an expression of the function, is in the statement, see
    /// [`ExpressionLocation::statement`]. `None` where it wasn't found, and for the arguments of
    /// a cursor, see [`Self::arguments`].
    ///
    /// Cost: O(log expressions).
    pub fn expression(&self, expr: &PLpgSqlExpr) -> Option<&EmbeddedStatement> {
        let location = match self.index_of(expr)? {
            ExpressionIndex::Statement(i, j) => self.statements.get(i)?.expressions.get(j)?,
            ExpressionIndex::Variable(i, j) => self.variables.get(i)?.expressions.get(j)?,
        };
        debug_assert!(
            std::ptr::eq(location.expr, expr),
            "the index is that of the expression"
        );
        location.statement.as_ref()
    }

    /// The arguments that `expr`, the arguments of a cursor of a statement of the function, are
    /// made of, see [`StatementLocation::arguments`]. Empty where they weren't found.
    ///
    /// Cost: O(log expressions).
    pub fn arguments(&self, expr: &PLpgSqlExpr) -> &[EmbeddedStatement] {
        match self.index_of(expr) {
            Some(ExpressionIndex::Statement(i, _)) => self
                .statements
                .get(i)
                .map_or(&[][..], |stmt| stmt.arguments.as_slice()),
            _ => &[],
        }
    }

    /// Where `expr` is in [`Self::statements`] or [`Self::variables`].
    ///
    /// Cost: O(log expressions).
    fn index_of(&self, expr: &PLpgSqlExpr) -> Option<ExpressionIndex> {
        let address = std::ptr::from_ref(expr) as usize;
        let found = self
            .by_address
            .binary_search_by_key(&address, |(address, _)| *address)
            .ok()?;
        Some(self.by_address.get(found)?.1)
    }
}

#[derive(Debug, Clone)]
pub struct StatementLocation<'f> {
    pub stmt: &'f PLpgSqlStmt,
    /// The statement's piece of the body's [`PlpgsqlSplit`]. `None` for a statement that
    /// PL/pgSQL adds, and where it wasn't found.
    pub piece: Option<usize>,
    /// A statement up to its `;`, or the head of one with a body: an `IF` up to its `THEN`, a
    /// loop up to its `LOOP`, a `CASE` up to its test expression and a block's `BEGIN`. `None`
    /// for a statement that PL/pgSQL adds, which has no line.
    pub range: Option<TextRange>,
    /// The expressions of [`PLpgSqlStmt::expressions`], in source order.
    pub expressions: Vec<ExpressionLocation<'f>>,
    /// The string constant whose value is the SQL that the statement runs, if it runs dynamic
    /// SQL, see [`PLpgSqlStmt::dynamic_query`]: its query, if that is a single string constant,
    /// or the value of the variable that its query names, if that is certainly one when the
    /// statement runs, like `'select 1'` of `sql := 'select 1'; EXECUTE sql`, see
    /// [`PlpgsqlBody::locate`].
    pub dynamic_value: Option<&'f PLpgSqlExpr>,
    /// The statements of the SQL of [`Self::dynamic_value`]: inside the constant, wherever it is
    /// written, split like Postgres splits it, see [`EmbeddedKind::PlpgsqlDynamicStatement`].
    pub dynamic_sql: Vec<EmbeddedStatement>,
    /// The arguments of the cursor that an `OPEN` or a `FOR` loop over a cursor passes, like
    /// `1` and `x := 2` of `OPEN c(1, x := 2)`, each a `SELECT` of its value, in source order:
    /// PL/pgSQL checks each value like any other expression, and then runs the query that it
    /// builds of them, in the order of the cursor's parameters, see
    /// [`PLpgSqlStmt::cursor_arguments`]. Empty if it passes none, and where they weren't found.
    pub arguments: Vec<EmbeddedStatement>,
}

impl StatementLocation<'_> {
    /// Where `expr`, one of the statement's expressions, is, see
    /// [`ExpressionLocation::statement`]. `None` where it wasn't found.
    ///
    /// Cost: O(expressions of the statement).
    pub fn expression(&self, expr: &PLpgSqlExpr) -> Option<&EmbeddedStatement> {
        self.expressions
            .iter()
            .find(|location| std::ptr::eq(location.expr, expr))?
            .statement
            .as_ref()
    }
}

/// An argument that an `OPEN` or a `FOR` loop over a cursor passes to the cursor, as written,
/// like `1` and `x := 2` of `OPEN c(1, x := 2)`, see [`PlpgsqlBody::cursor_arguments`]. Ranges
/// are offsets in the body's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorArgument {
    /// The name of the parameter and the `:=` or `=>` after it, of a named argument.
    pub name: Option<(TextRange, TextRange)>,
    /// From the first token of the value to its last, which PL/pgSQL copies into the query that
    /// it builds.
    pub value: TextRange,
    /// The index of the parameter among the cursor's parameters, which is the position of the
    /// value in the query that PL/pgSQL builds.
    pub parameter: usize,
}

#[derive(Debug, Clone)]
pub struct ExpressionLocation<'f> {
    pub expr: &'f PLpgSqlExpr,
    /// The expression's query, where it is in the statement and how their offsets map. `None`
    /// where it wasn't found, and for the arguments of a cursor, which are found one by one, see
    /// [`StatementLocation::arguments`].
    pub statement: Option<EmbeddedStatement>,
}

#[derive(Debug, Clone)]
pub struct VariableLocation<'f> {
    pub datum: &'f PLpgSqlDatum,
    /// Where the variable is declared, by its name. `None` for the parameters and the row of the
    /// `OUT` parameters, the variables that PL/pgSQL declares, like `found`, and fields of
    /// records: their line is 0 or -1.
    pub name: Option<TextRange>,
    /// The type that the declaration names, as written in the body, like `int[]`,
    /// `users%rowtype` or `public.mood`. `None` where the name isn't located, and for
    /// cursors, aliases and the variables of `FOR` loops, which name no type.
    pub declared_type: Option<String>,
    /// Where [`Self::declared_type`] is in the statement.
    pub declared_type_range: Option<TextRange>,
    /// The expressions of [`PLpgSqlDatum::expressions`].
    pub expressions: Vec<ExpressionLocation<'f>>,
}

/// The statement or expression at a cursor in a PL/pgSQL body that doesn't compile, and the
/// variables declared before it, read from the pieces of the body, see
/// [`PlpgsqlBody::uncompiled_at`].
#[derive(Debug, Clone)]
pub struct UncompiledStatement {
    /// The statement, or a `SELECT` of the expression, like the expressions of a body that
    /// compiles, see [`EmbeddedStatement::into_select`]. It ends at its last token, and is empty
    /// if it has none yet, like after the `:=` of an assignment: the cursor can be after it.
    pub statement: EmbeddedStatement,
    /// The variables that the `DECLARE` sections of the blocks around the statement declare
    /// before it, and those of the integer `FOR` loops around it, of the outermost block or loop
    /// first, each in the order of the declarations.
    pub blocks: Vec<Vec<DeclaredVariable>>,
    /// The `<<label>>` of each of [`Self::blocks`], if it has one, as PL/pgSQL reads it
    /// ([`opt_block_label`]).
    ///
    /// [`opt_block_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2448
    pub labels: Vec<Option<String>>,
}

/// A variable that a `DECLARE` section or an integer `FOR` loop declares, read from the text of
/// the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredVariable {
    pub name: String,
    /// The type as written, like `int[]` or `users%rowtype`, and `integer` for the variable of a
    /// `FOR` loop. `None` for cursors.
    pub type_name: Option<String>,
}

/// An expression found in the body.
struct Found {
    /// Where the expression is in the body's value.
    range: TextRange,
    /// The parts of the query that differ from the body, see [`OffsetMap::slice_replaced`].
    replaced: Vec<Escape>,
}

/// What a piece of the body is paired with, see [`PlpgsqlBody::locate`].
#[derive(Debug, Clone, Copy)]
enum Paired {
    /// The statement at this index of [`PlpgsqlLocations::statements`].
    Statement(usize),
    /// The variable at this index of [`PlpgsqlLocations::variables`].
    Variable(usize),
}

impl EmbeddedKind {
    /// The kind of the statement of `expr`, an expression of a PL/pgSQL body.
    pub fn of(expr: &PLpgSqlExpr) -> Self {
        if expr.is_statement() {
            EmbeddedKind::PlpgsqlStatement
        } else {
            EmbeddedKind::PlpgsqlExpression
        }
    }
}

impl PlpgsqlBody {
    /// The body of the PL/pgSQL function that `stmt` creates, or of the PL/pgSQL `DO` block
    /// `stmt` is, split into its pieces, and compiled, see [`PlpgsqlCompiled::of`]. `sql` is the
    /// text of `stmt`. `None` for other statements, and if the body can't be found in `sql`, like
    /// a string with an invalid escape.
    ///
    /// Takes O(statement): it is scanned once, the body split once, see [`PlpgsqlSplit`], and
    /// the statement compiled once, twice for a type that libpg_query doesn't know.
    pub fn of(stmt: &NodeEnum, sql: &str) -> Option<Self> {
        if Language::of_statement(stmt) != Some(Language::PlPgSql) {
            return None;
        }
        let tokens = tokens(sql)?;
        let body = match stmt {
            NodeEnum::CreateFunctionStmt(create_fn) => string_body(create_fn, &tokens, sql)?,
            _ => {
                let value = stmt.string_body()?;
                // The language of a `DO` can be a string constant too, which can't be the body.
                (0..tokens.len()).find_map(|i| StringBody::at(value, &tokens, i, sql))?
            }
        };
        let StringBody {
            value,
            range,
            offsets,
        } = body;
        let size = |offset: usize| TextSize::try_from(offset).ok();
        let split = PlpgsqlSplit::new(&value);
        let line_starts = std::iter::once(Some(TextSize::from(0)))
            .chain(value.match_indices('\n').map(|(i, _)| size(i + 1)))
            .collect::<Option<Vec<_>>>()?;
        debug_assert!(
            usize::from(range.end()) <= sql.len(),
            "the body is in the statement"
        );
        let compiled = PlpgsqlCompiled::of(stmt, sql, &value, &split);
        let (name, parameter_names) = match stmt {
            NodeEnum::CreateFunctionStmt(create_fn) => (
                Self::name_in(&tokens),
                Self::parameter_names_in(create_fn, &tokens, sql),
            ),
            _ => (None, Vec::new()),
        };
        Some(Self {
            value,
            range,
            offsets,
            split,
            line_starts,
            compiled,
            name,
            parameter_names,
        })
    }

    /// Where the function's name is in the statement that creates it, without its schema, like
    /// `f` of `create function public.f()`. `None` for a `DO` block.
    pub fn name(&self) -> Option<TextRange> {
        self.name
    }

    /// The last token of the name after `FUNCTION` or `PROCEDURE` among `tokens`, those of a
    /// `CREATE FUNCTION` or `CREATE PROCEDURE`: the token before the `(` of its parameters.
    fn name_in(tokens: &[ScanToken]) -> Option<TextRange> {
        let keyword = tokens
            .iter()
            .position(|token| matches!(token.token(), Token::Function | Token::Procedure))?;
        let open = keyword
            + tokens
                .get(keyword..)?
                .iter()
                .position(|token| token.token() == Token::Ascii40)?;
        tokens.get(open.checked_sub(1)?)?.range()
    }

    /// What libpg_query's PL/pgSQL compiler makes of the statement.
    pub fn compiled(&self) -> &PlpgsqlCompiled {
        &self.compiled
    }

    /// [`Self::compiled`], taken out of the body.
    pub fn into_compiled(self) -> PlpgsqlCompiled {
        self.compiled
    }

    /// The parse tree of the function, if libpg_query compiles it.
    pub fn function(&self) -> Option<&PLpgSqlFunction> {
        match &self.compiled {
            PlpgsqlCompiled::Function(function) => Some(function.as_ref()),
            PlpgsqlCompiled::RejectedWithoutCatalog(_) | PlpgsqlCompiled::Rejected(_) => None,
        }
    }

    /// Why Postgres rejects the body too, at the token that libpg_query names, see
    /// [`Self::error_range`], or else over the body. `None` if it compiles, or libpg_query
    /// rejects it only because it compiles without a catalog. A body that compiles but is nested
    /// too deeply to read has the information that says so, see [`SyntaxDiagnostic::is_too_deep`].
    ///
    /// Takes O(body), for a body that Postgres rejects.
    pub fn syntax_error(&self) -> Option<SyntaxDiagnostic> {
        let error = match &self.compiled {
            PlpgsqlCompiled::Rejected(error) => error,
            PlpgsqlCompiled::RejectedWithoutCatalog(pgls_query::Error::TooDeep) => {
                return Some(SyntaxDiagnostic::from(pgls_query::Error::TooDeep).span(self.range));
            }
            PlpgsqlCompiled::Function(_) | PlpgsqlCompiled::RejectedWithoutCatalog(_) => {
                return None;
            }
        };
        let range = self.error_range(error).unwrap_or(self.range);
        Some(SyntaxDiagnostic::new(error.to_string(), Some(range)))
    }

    /// Where the string constant of the body is in the statement.
    pub fn range(&self) -> TextRange {
        self.range
    }

    /// The range in the statement of the body without the whitespace around it.
    pub fn content_range(&self) -> Option<TextRange> {
        let value = self.value.as_str();
        let start = value.len() - value.trim_start_matches(Whitespace::CHARS).len();
        let end = value.trim_end_matches(Whitespace::CHARS).len().max(start);
        Some(self.to_statement(TextRange::new(
            TextSize::try_from(start).ok()?,
            TextSize::try_from(end).ok()?,
        )))
    }

    /// The texts of the comments of the body, in source order.
    pub fn comments(&self) -> impl Iterator<Item = &str> {
        self.split
            .tokens
            .iter()
            .filter(|token| token.is_comment())
            .map(|token| self.text(token.range))
    }

    /// The in-comment options of plpgsql_check in the comments of the body, in source order,
    /// see [`PlpgsqlCheckOption::in_comment`].
    ///
    /// Cost: a scan of each comment.
    pub fn plpgsql_check_options(&self) -> impl Iterator<Item = PlpgsqlCheckOption<'_>> {
        self.comments().flat_map(PlpgsqlCheckOption::in_comment)
    }

    /// The names of the table that the last in-comment option `relid` of plpgsql_check names,
    /// the table of the triggers of a trigger function, see [`PlpgsqlCheckOption::relid`]: the
    /// last one wins, like in plpgsql_check. `None` if the body has none, or it isn't a name.
    ///
    /// Cost: [`Self::plpgsql_check_options`].
    pub fn plpgsql_check_relid(&self) -> Option<Vec<String>> {
        self.plpgsql_check_options()
            .filter(|option| option.name.eq_ignore_ascii_case("relid"))
            .last()?
            .relid()
    }

    /// The range in the statement of line `lineno` of the body, counted like
    /// [`PLpgSqlStmt::lineno`]. `None` if the body has no such line.
    pub fn line_range(&self, lineno: i32) -> Option<TextRange> {
        self.line(lineno).map(|line| self.to_statement(line))
    }

    /// The range in the statement of the last `<<label>>` that ends at `offset` of the statement
    /// or before it. `label` is the name as PL/pgSQL reads it ([`opt_block_label`]), so
    /// `<<Outer>>` is `outer` and `<<"Outer">>` is `Outer`.
    ///
    /// Cost: O(pieces), a pass over the split's [`PlpgsqlPieceKind::Label`]s.
    ///
    /// [`opt_block_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2448
    pub fn label_before(&self, offset: TextSize, label: &str) -> Option<TextRange> {
        let offset = self.to_value(offset)?;
        let tokens = &self.split.tokens;
        self.split
            .pieces
            .iter()
            .rev()
            .filter(|piece| piece.kind == PlpgsqlPieceKind::Label && piece.range.end() <= offset)
            .find(|piece| {
                // `<<`, the name and `>>`, the last token of the piece.
                let name = self.split.token_index(piece.range.start()) + 1;
                tokens.get(name).is_some_and(|token| {
                    token.is_word() && Identifier::new(self.text(token.range)).name() == label
                }) && tokens.get(name + 1).is_some_and(|token| {
                    token.range.end() == piece.range.end() && self.text(token.range) == ">>"
                })
            })
            .map(|piece| self.to_statement(piece.range))
    }

    /// Where the statement at `piece` of the split names the label `label`, as PL/pgSQL reads it
    /// ([`opt_block_label`]), in the statement: for a block or loop, the name in the `<<label>>`
    /// before it, which declares the label, and the label after its `END`, which PL/pgSQL checks
    /// against it ([`check_labels`]); for `EXIT` and `CONTINUE`, the label after the keyword
    /// ([`stmt_exit`]), the second. `None` where the statement has no such name.
    ///
    /// Takes O(log pieces + log tokens).
    ///
    /// [`opt_block_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2448
    /// [`check_labels`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3877
    /// [`stmt_exit`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1721
    pub fn label_names(&self, piece: usize, label: &str) -> (Option<TextRange>, Option<TextRange>) {
        let pieces = &self.split.pieces;
        let Some(statement) = pieces.get(piece) else {
            return (None, None);
        };
        // The first and the end of the tokens of a piece.
        let tokens = |piece: &PlpgsqlPiece| {
            (
                self.split.token_index(piece.range.start()),
                self.split.token_index(piece.range.end()),
            )
        };
        // The label at the first token from `index` on that isn't a comment, before `end`.
        let name = |index: usize, end: usize| {
            let index = self.skip_comments(index, end).filter(|&index| {
                self.is_word(index) && Identifier::new(self.token_text(index)).name() == label
            })?;
            Some(self.to_statement(self.split.tokens.get(index)?.range))
        };
        if let PlpgsqlPieceKind::Statement(
            PlpgsqlStatementKind::Exit | PlpgsqlStatementKind::Continue,
        ) = statement.kind
        {
            let (first, end) = tokens(statement);
            return (None, name(first + 1, end));
        }
        // `<<`, the name and `>>`, right before the statement.
        let declaration = piece
            .checked_sub(1)
            .and_then(|before| pieces.get(before))
            .filter(|before| {
                before.kind == PlpgsqlPieceKind::Label && before.parent == statement.parent
            })
            .and_then(|before| {
                let (first, end) = tokens(before);
                name(first + 1, end)
            });
        // The `END` is the last piece in the statement, after the `LOOP` of a loop.
        let end = pieces
            .partition_point(|piece| piece.range.start() < statement.range.end())
            .checked_sub(1)
            .filter(|&last| last > piece)
            .and_then(|last| pieces.get(last))
            .filter(|end| {
                end.kind == PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::End)
                    && end.parent == Some(piece)
            })
            .and_then(|end_piece| {
                let (first, end) = tokens(end_piece);
                let after = match statement.kind {
                    PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block) => first + 1,
                    _ => self.skip_comments(first + 1, end)? + 1,
                };
                name(after, end)
            });
        (declaration, end)
    }

    /// The names of the (possibly qualified) name at `range` of the statement, like `outer` and
    /// `x` of `outer.x`, as PL/pgSQL reads them, each with its range in the statement. Empty if
    /// no name of the body starts at `range`.
    ///
    /// Takes O(log tokens + names).
    pub fn name_parts(&self, range: TextRange) -> Vec<(String, TextRange)> {
        let (Some(start), Some(end)) = (self.to_value(range.start()), self.to_value(range.end()))
        else {
            return Vec::new();
        };
        let (first, end) = (self.split.token_index(start), self.split.token_index(end));
        let Some((words, _)) = self.name_at(first, end) else {
            return Vec::new();
        };
        words
            .into_iter()
            .filter_map(|word| {
                let token = self.split.tokens.get(word)?;
                Some((
                    Identifier::new(self.text(token.range)).name(),
                    self.to_statement(token.range),
                ))
            })
            .collect()
    }

    /// The offset in the body's value of `offset` of the statement, if it is in the body.
    fn to_value(&self, offset: TextSize) -> Option<TextSize> {
        offset
            .checked_sub(self.range.start())
            .map(|offset| self.offsets.to_statement(offset))
    }

    /// The value of the body, which PL/pgSQL compiles and whose offsets [`Self::to_statement`]
    /// maps.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// The pieces and tokens of the body's value.
    pub fn split(&self) -> &PlpgsqlSplit {
        &self.split
    }

    /// The range in the statement of `range` in the body's value.
    pub fn to_statement(&self, range: TextRange) -> TextRange {
        let range = self.offsets.range_to_source(range) + self.range.start();
        debug_assert!(
            self.range.contains_range(range),
            "{range:?} is in the body {:?}",
            self.range
        );
        range
    }

    /// The range in the statement of the head of the body: its first token that isn't a comment,
    /// like `DECLARE` or `BEGIN`, and the comments before it. Where a finding about the whole
    /// function goes: it starts on the line of the body's first token, like plpgsql_check's
    /// findings without a statement. `None` if the body has no tokens.
    ///
    /// Takes O(comments before the head).
    pub fn head(&self) -> Option<TextRange> {
        let tokens = &self.split.tokens;
        let first = tokens.first()?;
        let head = tokens
            .iter()
            .find(|token| !token.is_comment())
            .unwrap_or(first);
        Some(self.to_statement(TextRange::new(first.range.start(), head.range.end())))
    }

    /// The range in the statement of the `END` of the body's block, where control reaches the end
    /// of the function: the last `END` of the body, which only a label, a `;` and comments can
    /// follow ([`pl_function`]). `None` if the body has none.
    ///
    /// Takes O(tokens after the `END`).
    ///
    /// [`pl_function`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L374
    pub fn end(&self) -> Option<TextRange> {
        let token = self
            .split
            .tokens
            .iter()
            .rev()
            .find(|token| token.kind == SyntaxKind::END_KW)?;
        Some(self.to_statement(token.range))
    }

    /// Where in the statement libpg_query's PL/pgSQL parser rejects the body, see
    /// [`pgls_query::Error::Plpgsql`]. A syntax error of the SQL of a statement or an expression
    /// is where the SQL parser puts it, in the first of [`ERROR_PIECES_MAX`] statements and
    /// expressions from the line of the error that it rejects with the same message: libpg_query
    /// doesn't keep the position of an error inside the body (`internalpos`). Otherwise it is the
    /// first token from the start of the line on whose text the message says it is at or near.
    /// The line can be one before the statement that fails, so the token can be an earlier one
    /// with the same text. `None` for an error without a line or a token, like `RETURN cannot
    /// have a parameter in function returning void`, and if the token isn't in the body, like
    /// the `SELECT` that PL/pgSQL writes for a `PERFORM`.
    ///
    /// Takes O(body), and a parse of each statement and expression it tries.
    pub fn error_range(&self, error: &pgls_query::Error) -> Option<TextRange> {
        let pgls_query::Error::Plpgsql {
            lineno: Some(lineno),
            message,
        } = error
        else {
            return None;
        };
        let near = error.near()?;
        let line = self.line(*lineno)?;
        if let Some(range) = self.sql_error_range(message, line) {
            return Some(self.to_statement(range));
        }
        let token = self
            .split
            .tokens
            .get(self.split.token_index(line.start())..)?
            .iter()
            .find(|token| self.text(token.range) == near)?;
        Some(self.to_statement(token.range))
    }

    /// The token where the SQL parser rejects the SQL of a statement or an expression from `line`
    /// on, with `message`, see [`Self::error_range`]. In the body.
    fn sql_error_range(&self, message: &str, line: TextRange) -> Option<TextRange> {
        let pieces = &self.split.pieces;
        let first = pieces.partition_point(|piece| piece.range.start() < line.start());
        let sql_pieces = pieces.get(first..)?.iter().filter(|piece| {
            matches!(
                piece.kind,
                PlpgsqlPieceKind::Query | PlpgsqlPieceKind::Expression
            )
        });
        for (index, piece) in sql_pieces.enumerate() {
            if index == ERROR_PIECES_MAX {
                tracing::debug!(
                    "looked for a syntax error in {ERROR_PIECES_MAX} statements and expressions"
                );
                return None;
            }
            // PL/pgSQL parses an expression as `SELECT <expression>`.
            let prefix = if piece.kind == PlpgsqlPieceKind::Expression {
                "SELECT "
            } else {
                ""
            };
            let sql = format!("{prefix}{}", self.text(piece.range));
            let Some((found, offset)) = pgls_query::syntax_error(&sql) else {
                continue;
            };
            if found != message {
                continue;
            }
            let offset = TextSize::try_from(offset.checked_sub(prefix.len())?).ok()?;
            let at = piece.range.start() + offset;
            let token = self.split.token_at(at)?;
            debug_assert!(piece.range.contains_range(token.range));
            return Some(token.range);
        }
        None
    }

    /// Where each parameter of the `CREATE FUNCTION` of this body is declared by its name in the
    /// statement, in the order of [`CreateFunctionStmt::parameters`], which is the order of the
    /// first datums of the function ([`plpgsql_compile_callback`]). `None` for a parameter
    /// without a name. Empty for a `DO` block.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
    pub fn parameter_names(&self) -> &[Option<TextRange>] {
        &self.parameter_names
    }

    /// [`Self::parameter_names`] among `tokens`, those of `create_fn`, whose text is `sql`. A
    /// parameter's location is that of its first token, its mode or its name, so the name is one
    /// of its first two tokens.
    ///
    /// Cost: a binary search of `tokens` per parameter.
    fn parameter_names_in(
        create_fn: &CreateFunctionStmt,
        tokens: &[ScanToken],
        sql: &str,
    ) -> Vec<Option<TextRange>> {
        create_fn
            .parameters
            .iter()
            .map(|param| {
                let Some(NodeEnum::FunctionParameter(param)) = &param.node else {
                    return None;
                };
                let location = TextSize::try_from(usize::try_from(param.location).ok()?).ok()?;
                let first = tokens.partition_point(|token| {
                    token.range().is_some_and(|range| range.start() < location)
                });
                let candidates = tokens.get(first..)?.iter().take(2);
                candidates
                    .filter_map(|token| Some((token.range()?, token.text(sql)?)))
                    .find(|(_, text)| {
                        !param.name.is_empty() && Identifier::new(text).name() == param.name
                    })
                    .map(|(range, _)| range)
            })
            .collect()
    }

    /// The variables that the statement at `location` names without an expression for them, by
    /// the index of their datum, and where it names them, label included, in source order.
    /// PL/pgSQL keeps the numbers of these variables instead of an expression:
    ///
    /// - the variable of a `RETURN x` or `RETURN NEXT x` ([`make_return_stmt`],
    ///   [`make_return_next_stmt`]),
    /// - the target of an assignment, `x := ...`, also with subscripts ([`stmt_assign`]),
    /// - the targets of the `INTO` of a SQL statement, an `EXECUTE` and a `FETCH`
    ///   ([`read_into_target`]),
    /// - the targets of `GET DIAGNOSTICS` ([`stmt_getdiag`]),
    /// - the variables of a loop over a query or an array ([`for_control`],
    ///   [`stmt_foreach_a`]). An integer loop and a loop over a cursor declare theirs.
    /// - the cursor of an `OPEN`, a `FETCH` or `MOVE`, a `CLOSE` and a loop over a cursor
    ///   ([`cursor_variable`], [`for_control`]),
    /// - and the parameters of the cursor that the arguments of an `OPEN` and of a loop over a
    ///   cursor name, like `p` of `OPEN c(p := 1)`, see [`Self::cursor_with_arguments`].
    ///
    /// A field of a record, like `r.f := ...`, names its record `r`, and its field `f` as the
    /// datum of the field, right after the record. `location` is where
    /// [`Self::locate`] found the statement and `function` the parse tree of this body. Names
    /// that aren't found where PL/pgSQL reads them are left out, and so are all targets of a
    /// list that doesn't have as many names as the tree has variables.
    ///
    /// Takes O(statement).
    ///
    /// [`make_return_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3355
    /// [`make_return_next_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3437
    /// [`stmt_assign`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L972
    /// [`read_into_target`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
    /// [`stmt_getdiag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1013
    /// [`for_control`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1366
    /// [`stmt_foreach_a`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1673
    /// [`cursor_variable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2282
    pub fn named_variables(
        &self,
        location: &StatementLocation<'_>,
        function: &PLpgSqlFunction,
    ) -> Vec<(usize, TextRange)> {
        let Some(range) = location.range else {
            return Vec::new();
        };
        let (Some(start), Some(end)) = (self.to_value(range.start()), self.to_value(range.end()))
        else {
            return Vec::new();
        };
        // The tokens of the statement, its `;` included.
        let (first, end) = (self.split.token_index(start), self.split.token_index(end));
        let usize_of = |dno: i32| usize::try_from(dno).ok();
        let one =
            |name: Option<Vec<usize>>, dno: i32| name.zip(usize_of(dno)).map(|named| vec![named]);
        let zip = |names: Option<Vec<Vec<usize>>>, datums: Vec<usize>| {
            names
                .filter(|names| names.len() == datums.len())
                .map(|names| names.into_iter().zip(datums).collect())
        };
        let list = |names, dno| zip(names, function.target_datums(dno));
        let named = match &location.stmt.node {
            Some(Node::StmtReturn(stmt)) if stmt.expr.is_none() => {
                one(self.returned_name(first, end, 1), stmt.retvarno)
            }
            Some(Node::StmtReturnNext(stmt)) if stmt.expr.is_none() => {
                one(self.returned_name(first, end, 2), stmt.retvarno)
            }
            Some(Node::StmtAssign(stmt)) => {
                let name = self.name_at(first, end).filter(|(_, after)| {
                    self.skip_comments(*after, end).is_some_and(|i| {
                        matches!(
                            self.split.tokens.get(i).map(|token| token.kind),
                            Some(SyntaxKind::COLON_EQUALS | SyntaxKind::EQ | SyntaxKind::L_BRACK)
                        )
                    })
                });
                one(name.map(|(words, _)| words), stmt.varno)
            }
            Some(Node::StmtExecsql(stmt)) if stmt.into => {
                let into = location
                    .expressions
                    .first()
                    .and_then(|expression| self.blanked_into(expression, first, end));
                list(self.target_names(into, end), stmt.target_dno)
            }
            Some(Node::StmtDynexecute(stmt)) if stmt.into => list(
                self.target_names(self.top_level_into(first, end), end),
                stmt.target_dno,
            ),
            Some(Node::StmtOpen(stmt)) => {
                let cursor = self.name_at(first + 1, end);
                Some(self.cursor_with_arguments(cursor, end, stmt.curvar, function))
            }
            Some(Node::StmtClose(stmt)) => one(self.cursor_name(first + 1, end), stmt.curvar),
            Some(Node::StmtFetch(stmt)) => {
                let cursor = one(self.fetched_cursor(first, end), stmt.curvar);
                let targets = (!stmt.is_move)
                    .then(|| {
                        let into = self.top_level_into(first, end);
                        list(self.target_names(into, end), stmt.target_dno)
                    })
                    .flatten();
                Some(cursor.into_iter().chain(targets).flatten().collect())
            }
            Some(Node::StmtGetdiag(stmt)) => {
                let targets = stmt.diag_items.iter().map(|item| usize_of(item.target));
                zip(
                    self.diagnostics_names(first, end),
                    targets.flatten().collect(),
                )
            }
            Some(Node::StmtFors(stmt)) => {
                list(self.loop_names(first, end, "for", &["in"]), stmt.var_dno)
            }
            Some(Node::StmtDynfors(stmt)) => {
                list(self.loop_names(first, end, "for", &["in"]), stmt.var_dno)
            }
            Some(Node::StmtForeachA(stmt)) => list(
                self.loop_names(first, end, "foreach", &["slice", "in"]),
                stmt.varno,
            ),
            Some(Node::StmtForc(stmt)) => {
                let cursor = self.loop_cursor(first, end);
                Some(self.cursor_with_arguments(cursor, end, stmt.curvar, function))
            }
            _ => None,
        };
        let span = |words: &[usize]| {
            let start = self.split.tokens.get(*words.first()?)?.range.start();
            let end = self.split.tokens.get(*words.last()?)?.range.end();
            Some(self.to_statement(TextRange::new(start, end)))
        };
        let mut datums = Vec::new();
        for (words, dno) in named.unwrap_or_default() {
            // A field of a record is a datum of its own, named by its record and its name.
            match function
                .datums
                .get(dno)
                .and_then(|datum| datum.node.as_ref())
            {
                Some(p_lpg_sql_datum::Node::Recfield(field)) => {
                    let (Some(record), Some((last, words))) =
                        (usize_of(field.recparentno), words.split_last())
                    else {
                        continue;
                    };
                    datums.extend(span(words).map(|span| (record, span)));
                    datums.extend(span(&[*last]).map(|span| (dno, span)));
                }
                Some(_) => datums.extend(span(&words).map(|span| (dno, span))),
                None => {}
            }
        }
        datums
    }

    /// The words of the variable that the `RETURN` statement at `first` returns, after its
    /// `keywords` first tokens and before its `;`.
    fn returned_name(&self, first: usize, end: usize, keywords: usize) -> Option<Vec<usize>> {
        let start = (first..end)
            .filter(|&i| !self.is_comment(i))
            .nth(keywords)?;
        let (words, after) = self.name_at(start, end)?;
        let semicolon = self.skip_comments(after, end)?;
        (self.split.tokens.get(semicolon)?.kind == SyntaxKind::SEMICOLON).then_some(words)
    }

    /// The words of the cursor of a `CLOSE`, the name at `index`, before `end`.
    fn cursor_name(&self, index: usize, end: usize) -> Option<Vec<usize>> {
        self.name_at(index, end).map(|(words, _)| words)
    }

    /// The words of the cursor of the `FETCH` or `MOVE` at `first`, among the tokens
    /// `first..end`: the name before its `INTO` or `;`, after the direction, which ends with
    /// `FROM` or `IN` outside of parentheses, or else right after the keyword
    /// ([`read_fetch_direction`]).
    ///
    /// [`read_fetch_direction`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3197
    fn fetched_cursor(&self, first: usize, end: usize) -> Option<Vec<usize>> {
        let is_from = |i: usize| self.is_keyword(i, "from") || self.is_keyword(i, "in");
        let mut depth = 0usize;
        let stop = (first + 1..end).find(|&i| {
            match self.split.tokens.get(i).map(|token| token.kind) {
                Some(SyntaxKind::L_PAREN | SyntaxKind::L_BRACK) => depth += 1,
                Some(SyntaxKind::R_PAREN | SyntaxKind::R_BRACK) => depth = depth.saturating_sub(1),
                Some(SyntaxKind::INTO_KW | SyntaxKind::SEMICOLON) => return depth == 0,
                _ => return depth == 0 && is_from(i),
            }
            false
        });
        let start = stop.filter(|&i| is_from(i)).unwrap_or(first) + 1;
        let (words, after) = self.name_at(start, end)?;
        let next = self.skip_comments(after, end)?;
        matches!(
            self.split.tokens.get(next)?.kind,
            SyntaxKind::INTO_KW | SyntaxKind::SEMICOLON
        )
        .then_some(words)
    }

    /// The words of the cursor `curvar`, a name and the index of the token after it, before
    /// `end`, and the words of each argument that names its parameter, like `p` of `c(p := 1)`
    /// and `c(p => 1)`, with the parameter's datum ([`read_cursor_args`]), in source order.
    ///
    /// [`read_cursor_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3955
    fn cursor_with_arguments(
        &self,
        cursor: Option<(Vec<usize>, usize)>,
        end: usize,
        curvar: i32,
        function: &PLpgSqlFunction,
    ) -> Vec<(Vec<usize>, usize)> {
        let Some((words, after)) = cursor else {
            return Vec::new();
        };
        let usize_of = |dno: i32| usize::try_from(dno).ok();
        let mut named: Vec<(Vec<usize>, usize)> = usize_of(curvar)
            .map(|dno| (words, dno))
            .into_iter()
            .collect();
        // The cursor's parameters, the fields of its row of arguments.
        let parameters = usize_of(curvar)
            .and_then(|dno| match function.datums.get(dno)?.node.as_ref()? {
                p_lpg_sql_datum::Node::Var(var) => usize_of(var.cursor_explicit_argrow),
                _ => None,
            })
            .and_then(|row| function.datums.get(row)?.node.as_ref());
        let Some(p_lpg_sql_datum::Node::Row(row)) = parameters else {
            return named;
        };
        let Some(open) = self
            .skip_comments(after, end)
            .filter(|&open| self.token_text(open) == "(")
        else {
            return named;
        };
        let mut depth = 0usize;
        let mut argument = true;
        for i in open..end {
            if self.is_comment(i) {
                continue;
            }
            match self.token_text(i) {
                "(" | "[" => depth += 1,
                ")" | "]" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                "," if depth == 1 => argument = true,
                _ if argument && depth == 1 => {
                    argument = false;
                    let assigns = self
                        .skip_comments(i + 1, end)
                        .is_some_and(|next| matches!(self.token_text(next), ":=" | "=>"));
                    let name = Identifier::new(self.token_text(i)).name();
                    let parameter = row.fields.iter().find(|field| field.name == name);
                    if let Some(dno) = parameter
                        .and_then(|field| usize_of(field.varno))
                        .filter(|_| assigns && self.is_word(i))
                    {
                        named.push((vec![i], dno));
                    }
                }
                _ => {}
            }
        }
        named
    }

    /// The words of the cursor of the loop over a cursor at `first`, `FOR r IN c`, before `end`,
    /// and the index of the token after them.
    fn loop_cursor(&self, first: usize, end: usize) -> Option<(Vec<usize>, usize)> {
        if !self.is_keyword(first, "for") {
            return None;
        }
        let (_, after) = self.name_at(first + 1, end)?;
        let keyword = self.skip_comments(after, end)?;
        if !self.is_keyword(keyword, "in") {
            return None;
        }
        self.name_at(keyword + 1, end)
    }

    /// The `INTO` of the SQL statement that `expression` is the query of, among the tokens
    /// `first..end` of its statement: the one whose text the query blanks
    /// ([`make_execsql_stmt`]). The query ends before an `INTO` at its end, since PL/pgSQL trims
    /// it. `None` if the query wasn't found.
    ///
    /// [`make_execsql_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3028
    fn blanked_into(
        &self,
        expression: &ExpressionLocation<'_>,
        first: usize,
        end: usize,
    ) -> Option<usize> {
        let found = expression.statement.as_ref()?.range;
        let start = self
            .offsets
            .to_statement(found.start().checked_sub(self.range.start())?);
        let query = expression.expr.query.as_bytes();
        (first..end).find(|&i| {
            self.split.tokens.get(i).is_some_and(|token| {
                token.kind == SyntaxKind::INTO_KW
                    && token.range.start().checked_sub(start).is_some_and(|at| {
                        query
                            .get(usize::from(at)..)
                            .is_none_or(|rest| rest.is_empty() || rest.starts_with(b"    "))
                    })
            })
        })
    }

    /// The first `INTO` among the tokens `first..end` outside of parentheses and brackets: where
    /// the query of an `EXECUTE` and its parameters end ([`read_sql_construct`]), and the one
    /// `INTO` of a `FETCH`.
    ///
    /// [`read_sql_construct`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2756
    fn top_level_into(&self, first: usize, end: usize) -> Option<usize> {
        let mut depth = 0usize;
        (first..end).find(|&i| {
            match self.split.tokens.get(i).map(|token| token.kind) {
                Some(SyntaxKind::L_PAREN | SyntaxKind::L_BRACK) => depth += 1,
                Some(SyntaxKind::R_PAREN | SyntaxKind::R_BRACK) => depth = depth.saturating_sub(1),
                Some(SyntaxKind::INTO_KW) => return depth == 0,
                _ => {}
            }
            false
        })
    }

    /// The words of each name of the `INTO [STRICT] target` at `into`, before `end`.
    fn target_names(&self, into: Option<usize>, end: usize) -> Option<Vec<Vec<usize>>> {
        self.read_into_target(into?, end).map(|(names, _)| names)
    }

    /// The words of each variable of the loop whose keyword is at `first`, a list of names
    /// before one of the keywords `before`.
    fn loop_names(
        &self,
        first: usize,
        end: usize,
        keyword: &str,
        before: &[&str],
    ) -> Option<Vec<Vec<usize>>> {
        if !self.is_keyword(first, keyword) {
            return None;
        }
        let (names, after) = self.names_at(first + 1, end)?;
        let next = self.skip_comments(after, end)?;
        before
            .iter()
            .any(|keyword| self.is_keyword(next, keyword))
            .then_some(names)
    }

    /// The words of the target of each item of the `GET [CURRENT | STACKED] DIAGNOSTICS target
    /// = item, ...` among the tokens `first..end`.
    fn diagnostics_names(&self, first: usize, end: usize) -> Option<Vec<Vec<usize>>> {
        let mut i = (first..end).find(|&i| self.is_keyword(i, "diagnostics"))? + 1;
        let mut names = Vec::new();
        loop {
            let (words, after) = self.name_at(i, end)?;
            names.push(words);
            let assign = self.skip_comments(after, end)?;
            if !matches!(
                self.split.tokens.get(assign)?.kind,
                SyntaxKind::COLON_EQUALS | SyntaxKind::EQ
            ) {
                return None;
            }
            let item = self.skip_comments(assign + 1, end)?;
            let next = self.skip_comments(item + 1, end)?;
            match self.split.tokens.get(next)?.kind {
                SyntaxKind::COMMA => i = next + 1,
                SyntaxKind::SEMICOLON => return Some(names),
                _ => return None,
            }
        }
    }

    /// The words of each name of the `INTO [STRICT] target` at `index`, before `end`, see
    /// [`Self::names_at`], and the index of the token after the last one.
    fn read_into_target(&self, index: usize, end: usize) -> Option<(Vec<Vec<usize>>, usize)> {
        let mut i = self.skip_comments(index + 1, end)?;
        if self.is_keyword(i, "strict") {
            i += 1;
        }
        self.names_at(i, end)
    }

    /// The words of each name of the list of names at `index`, separated by commas, before
    /// `end`, and the index of the token after the last one.
    fn names_at(&self, mut index: usize, end: usize) -> Option<(Vec<Vec<usize>>, usize)> {
        let mut names = Vec::new();
        loop {
            let (words, after) = self.name_at(index, end)?;
            names.push(words);
            match self.skip_comments(after, end) {
                Some(comma) if self.token_text(comma) == "," => index = comma + 1,
                _ => return Some((names, after)),
            }
        }
    }

    /// The indices of the words of the name at the first token from `index` on that isn't a
    /// comment, like `x`, `outer.x` or `r.f`, before `end`, and the index of the token after it.
    fn name_at(&self, index: usize, end: usize) -> Option<(Vec<usize>, usize)> {
        let mut i = self
            .skip_comments(index, end)
            .filter(|&i| self.is_word(i))?;
        let mut words = vec![i];
        loop {
            match self.skip_comments(i + 1, end) {
                Some(dot) if self.token_text(dot) == "." => {
                    i = self
                        .skip_comments(dot + 1, end)
                        .filter(|&i| self.is_word(i))?;
                    words.push(i);
                }
                _ => return Some((words, i + 1)),
            }
        }
    }

    /// The index of the first token from `index` on that isn't a comment, if it is before `end`.
    fn skip_comments(&self, mut index: usize, end: usize) -> Option<usize> {
        while self.is_comment(index) {
            index += 1;
        }
        (index < end).then_some(index)
    }

    /// Where the statements, expressions and variables of `function`, the parse tree of this
    /// body, are in the statement. The statements of the tree pair with the body's statements in
    /// order, by kind and line ([`PlpgsqlSplit::tree_statements`]), and its variables with the
    /// names that its declarations and `FOR` loops declare, by name and line. An expression is a
    /// piece of its statement or declaration whose text is its query, the first after the one
    /// before it.
    ///
    /// Takes O(body): one pass over the statements and one over the pieces, each compared with
    /// the queries of its statement that aren't found yet, which is one unless PL/pgSQL rewrote
    /// one.
    pub fn locate<'f>(&self, function: &'f PLpgSqlFunction) -> PlpgsqlLocations<'f> {
        let pieces = &self.split.pieces;
        let mut paired: Vec<Option<Paired>> = vec![None; pieces.len()];

        let body_statements: Vec<(usize, TextSize)> =
            self.split.tree_statements(function).collect();
        let mut next = 0;
        let mut statements = Vec::new();
        // The statements that pass arguments to a cursor, with their piece.
        let mut with_arguments = Vec::new();
        for stmt in function.statements() {
            if statements.len() == STATEMENTS_MAX {
                tracing::warn!(
                    "stopped locating the statements of a PL/pgSQL body after {STATEMENTS_MAX}"
                );
                break;
            }
            let piece = self.statement_piece(stmt, &body_statements, &mut next);
            if let Some(piece) = piece.and_then(|piece| paired.get_mut(piece)) {
                *piece = Some(Paired::Statement(statements.len()));
            }
            if let Some(piece) = piece
                && stmt.cursor_arguments().is_some()
            {
                with_arguments.push((statements.len(), piece));
            }
            let mut expressions = stmt.expressions();
            // The parameters of `RAISE` come before its options.
            if let Some(Node::StmtRaise(raise)) = &stmt.node {
                let options = raise.options.iter().filter(|o| o.expr.is_some()).count();
                let options = options.min(expressions.len());
                expressions.rotate_left(options);
            }
            statements.push(StatementLocation {
                stmt,
                piece,
                range: piece.and_then(|piece| self.statement_head(piece)),
                expressions: expressions
                    .into_iter()
                    .map(|expr| ExpressionLocation {
                        expr,
                        statement: None,
                    })
                    .collect(),
                dynamic_value: None,
                dynamic_sql: Vec::new(),
                arguments: Vec::new(),
            });
        }
        for (location, value) in statements.iter_mut().zip(self.dynamic_values(function)) {
            location.dynamic_value = value;
        }
        // The statements of dynamic SQL by the address of their value.
        let mut by_value: Vec<(usize, usize)> = statements
            .iter()
            .enumerate()
            .filter_map(|(index, location)| {
                Some((std::ptr::from_ref(location.dynamic_value?) as usize, index))
            })
            .collect();
        by_value.sort_unstable();
        let mut dynamic_sql = Vec::new();

        let mut variables: Vec<VariableLocation<'f>> = function
            .datums
            .iter()
            .map(|datum| VariableLocation {
                datum,
                name: None,
                declared_type: None,
                declared_type_range: None,
                expressions: datum
                    .expressions()
                    .into_iter()
                    .map(|expr| ExpressionLocation {
                        expr,
                        statement: None,
                    })
                    .collect(),
            })
            .collect();
        self.name_variables(&mut variables, &mut paired);

        // The expressions of the statements and variables, and the heads of the statements whose
        // head ends at a keyword or at their first expression.
        let mut next_expression = vec![0; statements.len()];
        let mut head_done = vec![false; statements.len()];
        let mut next_default = vec![0; variables.len()];
        for (index, piece) in pieces.iter().enumerate() {
            let Some(parent) = piece.parent else {
                continue;
            };
            match paired.get(parent).copied().flatten() {
                Some(Paired::Statement(at)) => {
                    let (Some(location), Some(next), Some(done), Some(statement)) = (
                        statements.get_mut(at),
                        next_expression.get_mut(at),
                        head_done.get_mut(at),
                        pieces.get(parent),
                    ) else {
                        continue;
                    };
                    let PlpgsqlPieceKind::Statement(kind) = statement.kind else {
                        continue;
                    };
                    let start = match (kind, piece.kind) {
                        // `PERFORM` is written as `SELECT`, and an assignment has its target.
                        (PlpgsqlStatementKind::Perform, PlpgsqlPieceKind::Expression)
                        | (PlpgsqlStatementKind::Assign, PlpgsqlPieceKind::Target) => {
                            statement.range.start()
                        }
                        (_, PlpgsqlPieceKind::Expression | PlpgsqlPieceKind::Query) => {
                            piece.range.start()
                        }
                        (_, PlpgsqlPieceKind::Keyword(keyword)) => {
                            if !*done {
                                *done = matches!(
                                    keyword,
                                    PlpgsqlKeyword::Then
                                        | PlpgsqlKeyword::Loop
                                        | PlpgsqlKeyword::When
                                );
                                if *done && keyword != PlpgsqlKeyword::When {
                                    location.range = location
                                        .range
                                        .map(|head| head.cover(self.to_statement(piece.range)));
                                }
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    let found = self.locate_expression(&mut location.expressions, next, start);
                    if found.is_some()
                        && let Some(expression) = next
                            .checked_sub(1)
                            .and_then(|found| location.expressions.get(found))
                    {
                        self.locate_dynamic_sql(
                            expression.expr,
                            start,
                            &by_value,
                            &mut dynamic_sql,
                        );
                    }
                    // The head of a `CASE` ends at its test expression.
                    if let Some(found) = found
                        && kind == PlpgsqlStatementKind::Case
                        && !*done
                    {
                        location.range = location.range.map(|head| head.cover(found));
                    }
                }
                Some(Paired::Variable(at)) => {
                    if let (Some(location), Some(next)) =
                        (variables.get_mut(at), next_default.get_mut(at))
                        && matches!(
                            piece.kind,
                            PlpgsqlPieceKind::Expression | PlpgsqlPieceKind::Query
                        )
                        && self
                            .locate_expression(&mut location.expressions, next, piece.range.start())
                            .is_some()
                        && let Some(expression) = next
                            .checked_sub(1)
                            .and_then(|found| location.expressions.get(found))
                    {
                        self.locate_dynamic_sql(
                            expression.expr,
                            piece.range.start(),
                            &by_value,
                            &mut dynamic_sql,
                        );
                    }
                }
                None => {}
            }
            debug_assert!(index > parent, "a parent comes before its pieces");
        }
        for (at, sql) in dynamic_sql {
            if let Some(location) = statements.get_mut(at) {
                location.dynamic_sql = sql;
            }
        }

        // The arguments of cursors, which aren't pieces: PL/pgSQL builds their query.
        for (at, piece) in with_arguments {
            if let Some(location) = statements.get_mut(at) {
                location.arguments = self
                    .arguments_of(location.stmt, function, piece)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|argument| {
                        let text = self.text(argument.value);
                        let found = Found {
                            range: argument.value,
                            replaced: Vec::new(),
                        };
                        self.embedded(text, found, EmbeddedKind::PlpgsqlExpression)
                            .into_select(text)
                    })
                    .collect();
            }
        }
        PlpgsqlLocations::new(statements, variables)
    }

    /// The arguments that each `OPEN` and `FOR` loop over a cursor of `function`, the parse tree
    /// of this body, passes to its cursor, with the query that PL/pgSQL builds of them
    /// ([`PLpgSqlStmt::cursor_arguments`]), in the order of [`PLpgSqlFunction::statements`]: as
    /// written, in source order, see [`CursorArgument`]. A statement is left out where they
    /// weren't found.
    ///
    /// Takes O(statements), and O(statement) for each statement that passes arguments.
    pub fn cursor_arguments<'f>(
        &self,
        function: &'f PLpgSqlFunction,
    ) -> Vec<(&'f PLpgSqlExpr, Vec<CursorArgument>)> {
        let body_statements: Vec<(usize, TextSize)> =
            self.split.tree_statements(function).collect();
        let mut next = 0;
        let mut arguments = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            if index == STATEMENTS_MAX {
                tracing::warn!(
                    "stopped locating the cursor arguments of a PL/pgSQL body after \
                     {STATEMENTS_MAX} statements"
                );
                break;
            }
            // Every statement moves `next` past its piece.
            let piece = self.statement_piece(stmt, &body_statements, &mut next);
            if let (Some(query), Some(piece)) = (stmt.cursor_arguments(), piece)
                && let Some(written) = self.arguments_of(stmt, function, piece)
            {
                arguments.push((query, written));
            }
        }
        arguments
    }

    /// The arguments of the cursor that `stmt`, an `OPEN` or a `FOR` loop over a cursor at
    /// `piece` of the split, passes, in source order, see [`CursorArgument`]. PL/pgSQL checks the
    /// value of each like any other expression ([`read_cursor_args`]). An argument is a value or
    /// `name := value`, up to a `,` or the `)` outside of parentheses and brackets, and its value runs from its
    /// first token to its last. `None` if `stmt` passes no arguments, and if the values aren't
    /// those of the query that PL/pgSQL builds of them: the text of each value, in the order of
    /// the cursor's parameters, each followed by ` AS name` if any argument is named, separated
    /// by `, `.
    ///
    /// Takes O(statement).
    ///
    /// [`read_cursor_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
    fn arguments_of(
        &self,
        stmt: &PLpgSqlStmt,
        function: &PLpgSqlFunction,
        piece: usize,
    ) -> Option<Vec<CursorArgument>> {
        let query = stmt.cursor_arguments()?;
        let parameters = function.cursor_parameters(stmt)?;
        let range = self.split.pieces.get(piece)?.range;
        let end = self.split.token_index(range.end());
        let kind = |i: usize| self.split.tokens.get(i).map(|token| token.kind);
        // The `(` after the name of the cursor.
        let mut start = (self.split.token_index(range.start())..end)
            .find(|&i| kind(i) == Some(SyntaxKind::L_PAREN))?
            + 1;

        // The value of each argument, in source order and by the position of its parameter.
        let mut written = Vec::with_capacity(parameters.len());
        let mut values = vec![None; parameters.len()];
        let mut any_named = false;
        for position in 0..parameters.len() {
            let mut depth = 0usize;
            let terminator = (start..end).find(|&i| {
                match kind(i) {
                    Some(SyntaxKind::L_PAREN | SyntaxKind::L_BRACK) => depth += 1,
                    Some(SyntaxKind::R_PAREN) if depth == 0 => return true,
                    Some(SyntaxKind::R_PAREN | SyntaxKind::R_BRACK) => {
                        depth = depth.saturating_sub(1);
                    }
                    Some(SyntaxKind::COMMA) => return depth == 0,
                    _ => {}
                }
                false
            })?;
            let mut first = self.skip_comments(start, terminator)?;
            let mut position = position;
            let mut name = None;
            // The name can be a keyword of SQL, like `name` or `value`, which PL/pgSQL doesn't know.
            if let Some(operator) = self.skip_comments(first + 1, terminator)
                && matches!(self.token_text(operator), ":=" | "=>")
            {
                let parameter = Identifier::new(self.token_text(first)).name();
                position = parameters
                    .iter()
                    .position(|candidate| candidate.name == parameter)?;
                name = Some((
                    self.split.tokens.get(first)?.range,
                    self.split.tokens.get(operator)?.range,
                ));
                first = self.skip_comments(operator + 1, terminator)?;
                any_named = true;
            }
            let last = (first..terminator).rev().find(|&i| !self.is_comment(i))?;
            let value = TextRange::new(
                self.split.tokens.get(first)?.range.start(),
                self.split.tokens.get(last)?.range.end(),
            );
            let slot = values.get_mut(position)?;
            if slot.is_some() {
                return None;
            }
            *slot = Some(value);
            written.push(CursorArgument {
                name,
                value,
                parameter: position,
            });
            start = terminator + 1;
        }

        // The query is made of the values.
        let mut rest = query.query.as_str();
        for (index, (value, parameter)) in values.iter().zip(parameters).enumerate() {
            rest = rest.strip_prefix(self.text((*value)?))?;
            if any_named {
                // The name, quoted unless it is a lower case name that isn't a keyword:
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/ruleutils.c#L13062
                let quoted = format!("\"{}\"", parameter.name.replace('"', "\"\""));
                rest = rest.strip_prefix(" AS ")?;
                rest = [quoted.as_str(), parameter.name.as_str()]
                    .into_iter()
                    .find_map(|name| rest.strip_prefix(name))?;
            }
            if index + 1 < parameters.len() {
                rest = rest.strip_prefix(", ")?;
            }
        }
        if !rest.is_empty() {
            return None;
        }
        Some(written)
    }

    /// The statement of the body that `stmt`, a statement of the tree, is: the first of
    /// `statements` from `next` on, the statements of [`PlpgsqlSplit::tree_statements`], on its
    /// line and of its kind. Moves `next` past it. `None` for a statement without a line, which
    /// PL/pgSQL adds.
    fn statement_piece(
        &self,
        stmt: &PLpgSqlStmt,
        statements: &[(usize, TextSize)],
        next: &mut usize,
    ) -> Option<usize> {
        let lineno = usize::try_from(stmt.lineno()).ok().filter(|&n| n > 0)?;
        let kind = PlpgsqlStatementKind::of(stmt)?;
        // Statements of the body before the line aren't in the tree.
        while statements
            .get(*next)
            .is_some_and(|&(_, at)| self.lineno_of(at) < lineno)
        {
            *next += 1;
        }
        let rest = statements.get(*next..)?;
        let position = rest
            .iter()
            .take_while(|&&(_, at)| self.lineno_of(at) == lineno)
            .position(|&(piece, _)| {
                self.split.pieces.get(piece).map(|piece| piece.kind)
                    == Some(PlpgsqlPieceKind::Statement(kind))
            })?;
        *next += position + 1;
        rest.get(position).map(|&(piece, _)| piece)
    }

    /// The head of the statement at `piece`, as far as the statement itself tells: a block's
    /// `BEGIN`, the first token of a statement with a body, which its `THEN`, `LOOP` or test
    /// expression extends in [`Self::locate`], and any other statement up to its `;`.
    fn statement_head(&self, piece: usize) -> Option<TextRange> {
        let statement = self.split.pieces.get(piece)?;
        let range = match statement.kind {
            PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block) => {
                self.split
                    .pieces
                    .get(piece + 1..)?
                    .iter()
                    .find(|keyword| {
                        keyword.parent == Some(piece)
                            && keyword.kind == PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::Begin)
                    })?
                    .range
            }
            PlpgsqlPieceKind::Statement(
                PlpgsqlStatementKind::If
                | PlpgsqlStatementKind::Case
                | PlpgsqlStatementKind::Loop
                | PlpgsqlStatementKind::While
                | PlpgsqlStatementKind::For
                | PlpgsqlStatementKind::Foreach,
            ) => self.split.token_at(statement.range.start())?.range,
            _ => statement.range,
        };
        Some(self.to_statement(range))
    }

    /// Pairs the variables with the names that declare them: those of the declarations, with
    /// their type as written, and the variable of each `FOR` loop, which declares the record of
    /// a loop over a cursor, in source order, by line and name. A variable whose declaration has
    /// expressions is paired with its piece in `paired`.
    fn name_variables(
        &self,
        variables: &mut [VariableLocation<'_>],
        paired: &mut [Option<Paired>],
    ) {
        let pieces = &self.split.pieces;
        let start = |piece: usize| pieces.get(piece).map(|piece| piece.range.start());
        // In the order of the pieces that declare them, which puts the arguments of a cursor
        // before it, like PL/pgSQL.
        let declarations = self.split.declarations.iter().filter_map(|declaration| {
            let piece = match declaration.kind {
                PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::Cursor => {
                    Some(declaration.piece)
                }
                PlpgsqlDeclarationKind::CursorArgument | PlpgsqlDeclarationKind::LoopVariable => {
                    None
                }
                PlpgsqlDeclarationKind::Alias => return None,
            };
            let data_type = match declaration.kind {
                PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::CursorArgument => {
                    declaration.data_type
                }
                _ => None,
            };
            Some((
                start(declaration.piece)?,
                declaration.name,
                piece,
                data_type,
            ))
        });
        let loops = pieces.iter().filter_map(|piece| {
            let parent = piece.parent?;
            (piece.kind == PlpgsqlPieceKind::Target
                && pieces.get(parent)?.kind
                    == PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::For))
            .then_some((start(parent)?, piece.range, None, None))
        });
        let mut names: Vec<(TextSize, TextRange, Option<usize>, Option<TextRange>)> =
            declarations.chain(loops).collect();
        names.sort_by_key(|(start, _, _, _)| *start);
        // The variable of an integer `FOR` loop is a declaration and the loop's target.
        names.dedup_by_key(|(_, name, _, _)| *name);

        let mut next = 0;
        for (index, variable) in variables.iter_mut().enumerate() {
            let refname = match &variable.datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) => var.refname.as_str(),
                Some(p_lpg_sql_datum::Node::Row(row)) => row.refname.as_str(),
                Some(p_lpg_sql_datum::Node::Rec(rec)) => rec.refname.as_str(),
                Some(p_lpg_sql_datum::Node::Recfield(_)) | None => continue,
            };
            let Some(lineno) = variable
                .datum
                .lineno()
                .and_then(|lineno| usize::try_from(lineno).ok())
                .filter(|&lineno| lineno > 0)
            else {
                continue;
            };
            while names
                .get(next)
                .is_some_and(|(_, name, _, _)| self.lineno_of(name.start()) < lineno)
            {
                next += 1;
            }
            let Some(rest) = names.get(next..) else {
                continue;
            };
            let Some(position) = rest
                .iter()
                .take_while(|(_, name, _, _)| self.lineno_of(name.start()) == lineno)
                .position(|(_, name, _, _)| Identifier::new(self.text(*name)).name() == refname)
            else {
                continue;
            };
            let Some(&(_, name, piece, data_type)) = rest.get(position) else {
                continue;
            };
            next += position + 1;
            variable.name = Some(self.to_statement(name));
            variable.declared_type = data_type.map(|data_type| self.text(data_type).to_owned());
            variable.declared_type_range = data_type.map(|data_type| self.to_statement(data_type));
            if let Some(piece) = piece.and_then(|piece| paired.get_mut(piece)) {
                *piece = Some(Paired::Variable(index));
            }
        }
    }

    /// Locates the first of `expressions` from `next` on whose query is the text at `start` of
    /// the body's value, and moves `next` past it. Returns where it is in the statement.
    fn locate_expression(
        &self,
        expressions: &mut [ExpressionLocation<'_>],
        next: &mut usize,
        start: TextSize,
    ) -> Option<TextRange> {
        let rest = expressions.get_mut(*next..)?;
        let (position, found) = rest.iter().enumerate().find_map(|(position, expression)| {
            Some((position, self.found_at(&expression.expr.query, start)?))
        })?;
        let expression = rest.get_mut(position)?;
        let statement = self.expression(expression.expr, found);
        let range = statement.range;
        expression.statement = Some(statement);
        *next += position + 1;
        Some(range)
    }

    /// Where each statement of `function` ends in the statement that holds the body, in the
    /// order of [`PLpgSqlFunction::statements`], with `locations` its
    /// [`Self::locate`]: the end of the [`StatementLocation::range`] of a statement without a
    /// body, and the `;` after the `END` of one with a body, like `END IF;`. `None` where it isn't
    /// known: for a statement without a range, and one with a body that has such a statement.
    ///
    /// A statement with a body ends at the first `END` after the end of its head, its expressions
    /// and its nested statements: what may come between, like the `ELSE` of an empty branch or
    /// the condition of an exception handler, has no `END`, and the `END` of a SQL `CASE` is in
    /// an expression.
    ///
    /// Cost: O(statements), plus a scan of the tokens from the end of the nested statements to
    /// the `END` of each statement with a body; these don't overlap, so O(body) in all.
    pub fn statement_ends(
        &self,
        function: &PLpgSqlFunction,
        locations: &PlpgsqlLocations<'_>,
    ) -> Vec<Option<TextSize>> {
        let statements: Vec<&PLpgSqlStmt> = function.statements().collect();
        debug_assert_eq!(
            statements.len(),
            locations.statements.len(),
            "the locations are those of the function"
        );
        // The number of statements in the subtree of each statement, itself included: in the
        // order of `statements`, depth first, its children follow it one subtree after the other.
        let mut sizes = vec![1usize; statements.len()];
        let mut ends: Vec<Option<TextSize>> = vec![None; statements.len()];
        for index in (0..statements.len()).rev() {
            let (Some(stmt), Some(location)) =
                (statements.get(index), locations.statements.get(index))
            else {
                continue;
            };
            let mut known = true;
            let mut inner_end = location.range.map(TextRange::end);
            for expression in &location.expressions {
                let end = expression.statement.as_ref().map(|found| found.range.end());
                inner_end = inner_end.max(end);
            }
            let mut size = 1;
            let mut child = index + 1;
            for _ in 0..stmt.children().len() {
                let (Some(child_size), Some(child_end), Some(child_stmt)) =
                    (sizes.get(child), ends.get(child), statements.get(child))
                else {
                    break;
                };
                known &= child_end.is_some() || !child_stmt.has_body();
                inner_end = inner_end.max(*child_end);
                size += child_size;
                child += child_size;
            }
            if let Some(size_slot) = sizes.get_mut(index) {
                *size_slot = size;
            }
            let end = match (location.range, stmt.has_body()) {
                (None, _) => None,
                (Some(range), false) => Some(range.end()),
                (Some(_), true) if known => inner_end.and_then(|end| self.end_after(end)),
                (Some(_), true) => None,
            };
            if let Some(end_slot) = ends.get_mut(index) {
                *end_slot = end;
            }
        }
        ends
    }

    /// The end in the statement of the `;` after the first `END` at `offset` of the statement or
    /// after it, the end of a statement with a body. The block of the function, which PL/pgSQL
    /// nests in a block of its own when it has a label or exception handlers ([`add_dummy_return`]),
    /// needs no `;`: without one, it ends at the last token of the body.
    ///
    /// [`add_dummy_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
    fn end_after(&self, offset: TextSize) -> Option<TextSize> {
        let offset = self
            .offsets
            .to_statement(offset.checked_sub(self.range.start())?);
        let tokens = &self.split.tokens;
        let is = |i: usize, kind: SyntaxKind| tokens.get(i).is_some_and(|token| token.kind == kind);
        let first = self.split.token_index(offset);
        let end = (first..tokens.len()).find(|&i| is(i, SyntaxKind::END_KW))?;
        let semicolon = (end..tokens.len()).find(|&i| is(i, SyntaxKind::SEMICOLON));
        let last = match semicolon {
            Some(semicolon) => semicolon,
            None => (end..tokens.len()).rev().find(|&i| !self.is_comment(i))?,
        };
        Some(self.to_statement(tokens.get(last)?.range).end())
    }

    /// The range in the body's value of line `lineno`, without its `\n`. `None` if the body has
    /// no such line, like for line 0 of the parameters and of the statements that PL/pgSQL adds,
    /// and line -1 of the row of the `OUT` parameters.
    fn line(&self, lineno: i32) -> Option<TextRange> {
        let index = usize::try_from(lineno).ok()?.checked_sub(1)?;
        let start = *self.line_starts.get(index)?;
        let end = self
            .line_starts
            .get(index + 1)
            .map_or(TextSize::of(self.value.as_str()), |next| {
                *next - TextSize::of("\n")
            });
        Some(TextRange::new(start, end))
    }

    /// The line of `offset` of the body's value, as PL/pgSQL counts them, see [`Self::line`].
    fn lineno_of(&self, offset: TextSize) -> usize {
        self.line_starts.partition_point(|&start| start <= offset)
    }

    fn text(&self, range: TextRange) -> &str {
        self.value
            .get(std::ops::Range::<usize>::from(range))
            .unwrap_or_default()
    }

    /// The text of the token at `index` of the split.
    fn token_text(&self, index: usize) -> &str {
        self.split
            .tokens
            .get(index)
            .map_or("", |token| self.text(token.range))
    }

    fn is_comment(&self, index: usize) -> bool {
        self.split
            .tokens
            .get(index)
            .is_some_and(PlpgsqlToken::is_comment)
    }

    /// Whether the token at `index` is a word, a keyword or an identifier, quoted or not.
    fn is_word(&self, index: usize) -> bool {
        self.split
            .tokens
            .get(index)
            .is_some_and(PlpgsqlToken::is_word)
    }

    fn is_keyword(&self, index: usize, keyword: &str) -> bool {
        self.is_word(index) && self.token_text(index).eq_ignore_ascii_case(keyword)
    }

    /// The expression whose query is `query` at `start` of the body's value: the text from
    /// `start` on is a copy of the query, except for what PL/pgSQL rewrites, see the module
    /// documentation. Takes O(query).
    fn found_at(&self, query: &str, start: TextSize) -> Option<Found> {
        // The `WHEN` values of a `CASE` with a test expression are compared to a variable.
        let (prefix, inner, suffix) = match query
            .strip_prefix('"')
            .and_then(|rest| rest.strip_prefix(CASE_VARIABLE_PREFIX))
            .and_then(|rest| rest.split_once("\" IN ("))
            .and_then(|(_, values)| values.strip_suffix(')'))
        {
            Some(values) => (query.len() - values.len() - 1, values, 1),
            None => (0, query, 0),
        };
        let size = |offset: usize| TextSize::try_from(offset).ok();
        let text = self.value.get(usize::from(start)..)?;
        let mut replaced = Vec::new();
        let perform = "perform".len();
        let len = match (inner.strip_prefix("SELECT"), text.get(..perform)) {
            // `PERFORM` is written as `SELECT`, which is one byte shorter.
            (Some(rest), Some(keyword))
                if keyword.eq_ignore_ascii_case("perform")
                    && text.get(perform..perform + rest.len()) == Some(rest) =>
            {
                replaced.push(Escape {
                    statement: TextRange::up_to(TextSize::of("SELECT")),
                    source: TextRange::up_to(TextSize::of("perform")),
                });
                inner.len() + 1
            }
            _ => {
                let copy = text.get(..inner.len())?;
                if copy != inner {
                    // The `INTO target` of a SQL statement is blanked in its query, up to the
                    // token after it.
                    let into = inner
                        .bytes()
                        .zip(copy.bytes())
                        .position(|(query, text)| query != text)?;
                    let blank = inner
                        .get(into..)?
                        .bytes()
                        .take_while(|&byte| byte == b' ')
                        .count();
                    let target = TextRange::new(size(into)?, size(into + blank)?);
                    if !copy
                        .get(into..into + "into".len())
                        .is_some_and(|word| word.eq_ignore_ascii_case("into"))
                        || inner.get(into + blank..) != copy.get(into + blank..)
                    {
                        return None;
                    }
                    replaced.push(Escape {
                        statement: target,
                        source: target,
                    });
                }
                inner.len()
            }
        };
        let mut found = Found {
            range: TextRange::at(start, size(len)?),
            replaced,
        };
        if prefix > 0 {
            let len = found.range.len();
            let at = |offset: TextSize| TextRange::empty(offset);
            for part in &mut found.replaced {
                part.statement += size(prefix)?;
            }
            found.replaced.insert(
                0,
                Escape {
                    statement: TextRange::up_to(size(prefix)?),
                    source: at(0.into()),
                },
            );
            found.replaced.push(Escape {
                statement: TextRange::at(size(prefix)? + size(inner.len())?, size(suffix)?),
                source: at(len),
            });
        }
        Some(found)
    }

    /// The expression `expr`, `found` in the statement: a statement as it is, and any other
    /// expression as a `SELECT` of its value, see [`EmbeddedStatement::into_select`]. An
    /// assignment whose value can't be found stays as it is, which doesn't parse.
    fn expression(&self, expr: &PLpgSqlExpr, found: Found) -> EmbeddedStatement {
        let embedded = self.embedded(&expr.query, found, EmbeddedKind::of(expr));
        match expr.value() {
            Some(value) if !expr.is_statement() => embedded.into_select(value),
            _ => embedded,
        }
    }

    /// The [`StatementLocation::dynamic_value`] of each statement of
    /// [`PLpgSqlFunction::statements`] of `function`, the parse tree of this body, in its order:
    /// the query of its dynamic SQL if that is a single string constant, see
    /// [`PLpgSqlExpr::string_constant`], or else the value of the variable that the query names,
    /// see [`PLpgSqlExpr::variable_name`], if that is certainly a string constant when the
    /// statement runs:
    ///
    /// - The name is that of one variable of the function, a `text`, which keeps the value as it
    ///   is, see [`PLpgSqlType::is_text`]: no other variable, no parameter and no
    ///   `ALIAS FOR` has it, so PL/pgSQL resolves it to that one ([`resolve_column_ref`]).
    /// - It has one value: its default, which PL/pgSQL assigns at the start of its block
    ///   ([`exec_stmt_block`]), and the statement is in that block, or else the value of one
    ///   assignment `name := value`, which control passes on every path to the statement, see
    ///   [`PlpgsqlFlow::passes`]. No other statement assigns it, as a target of `INTO`, `FETCH`
    ///   or `GET DIAGNOSTICS` or as the variable of a loop (see [`PLpgSqlStmt::targets`]), and no
    ///   `CALL` names it, which may pass it to an `OUT` parameter.
    ///
    /// Anything else, like a parameter, whose value the caller passes, isn't traced, nor a value
    /// that several statements run: each finding in it would repeat where it is written.
    ///
    /// Cost: a scan and a parse of each query of dynamic SQL. If one names a variable,
    /// [`PlpgsqlFlow::of`], one pass over the datums, declarations and statements, a scan of the
    /// query of each `CALL`, and O(depth) for each statement that names one.
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1663
    pub fn dynamic_values<'f>(
        &self,
        function: &'f PLpgSqlFunction,
    ) -> Vec<Option<&'f PLpgSqlExpr>> {
        let all: Vec<&PLpgSqlStmt> = function.statements().take(STATEMENTS_MAX).collect();
        let mut values = Vec::with_capacity(all.len());
        let mut named: Vec<(usize, String)> = Vec::new();
        for (index, stmt) in all.iter().enumerate() {
            let mut value = None;
            if let Some(query) = stmt.dynamic_query() {
                if query.string_constant().is_some() {
                    value = Some(query);
                } else if let Some(name) = query.variable_name() {
                    named.push((index, name));
                }
            }
            values.push(value);
        }
        if named.is_empty() {
            return values;
        }
        let mut names: Vec<&str> = named.iter().map(|(_, name)| name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let wanted = |name: &str| names.binary_search(&name).is_ok();

        // The one datum of each name, `None` if several have it or an alias does.
        let mut datums: Vec<(&str, Option<usize>)> = Vec::new();
        for (dno, datum) in function.datums.iter().enumerate() {
            if let Some(name) = datum.name().filter(|name| wanted(name)) {
                datums.push((name, Some(dno)));
            }
        }
        for declaration in &self.split.declarations {
            if declaration.kind != PlpgsqlDeclarationKind::Alias {
                continue;
            }
            let alias = Identifier::new(self.text(declaration.name)).name();
            if let Some(name) = names.iter().find(|name| **name == alias) {
                datums.push((name, None));
            }
        }
        datums.sort_unstable_by_key(|(name, _)| *name);
        let dno_named = |name: &str| {
            let start = datums.partition_point(|(datum, _)| *datum < name);
            let end = datums.partition_point(|(datum, _)| *datum <= name);
            match datums.get(start..end)? {
                [(_, dno)] => *dno,
                _ => None,
            }
        };
        let parameters: Vec<usize> = function
            .input_parameters()
            .into_iter()
            .chain(function.output_parameters())
            .collect();

        // The statements that assign each datum, and the names that a `CALL` passes.
        let mut writes: Vec<(usize, Option<usize>)> = vec![(0, None); function.datums.len()];
        let mut called: Vec<String> = Vec::new();
        for (index, stmt) in all.iter().enumerate() {
            for target in stmt.targets() {
                let members = function
                    .datums
                    .get(target)
                    .map(PLpgSqlDatum::members)
                    .unwrap_or_default();
                for dno in std::iter::once(target).chain(members) {
                    if let Some((count, last)) = writes.get_mut(dno) {
                        *count += 1;
                        *last = Some(index);
                    }
                }
            }
            if matches!(stmt.node, Some(Node::StmtCall(_))) {
                for expr in stmt.expressions() {
                    let Ok(scanned) = pgls_query::scan(&expr.query) else {
                        // Unknown names: none is traced.
                        called.extend(names.iter().map(|name| (*name).to_owned()));
                        continue;
                    };
                    called.extend(
                        scanned
                            .tokens
                            .iter()
                            .filter_map(|token| token.text(&expr.query))
                            .map(|text| Identifier::new(text).name())
                            .filter(|name| wanted(name)),
                    );
                }
            }
        }

        called.sort_unstable();
        called.dedup();

        let flow = PlpgsqlFlow::of(function);
        let mut traced: Vec<(usize, usize, &PLpgSqlExpr)> = Vec::new();
        // Whether a block around the statement at `index`, or the function's block, declares the
        // datum `dno`.
        let declares = |dno: usize, index: usize| {
            let declared = |block: &PLpgSqlStmtBlock| {
                block
                    .initvarnos
                    .iter()
                    .any(|&declared| usize::try_from(declared).ok() == Some(dno))
            };
            let mut current = Some(index);
            while let Some(at) = current {
                if let Some(Node::StmtBlock(block)) =
                    all.get(at).and_then(|stmt| stmt.node.as_ref())
                    && declared(block)
                {
                    return true;
                }
                current = flow.statements.get(at).and_then(|flow| flow.parent);
            }
            function.action.as_ref().is_some_and(declared)
        };
        for (index, name) in &named {
            let index = *index;
            let Some(dno) = dno_named(name) else {
                continue;
            };
            if parameters.contains(&dno) || called.binary_search(name).is_ok() {
                continue;
            }
            let Some(p_lpg_sql_datum::Node::Var(var)) = function
                .datums
                .get(dno)
                .and_then(|datum| datum.node.as_ref())
            else {
                continue;
            };
            if !var.datatype.as_ref().is_some_and(PLpgSqlType::is_text) {
                continue;
            }
            let value = match (var.default_val.as_ref(), writes.get(dno)) {
                (Some(default), Some((0, _))) if declares(dno, index) => default,
                (None, Some((1, Some(assignment)))) if flow.passes(*assignment, index) => {
                    let Some(Node::StmtAssign(assign)) =
                        all.get(*assignment).and_then(|stmt| stmt.node.as_ref())
                    else {
                        continue;
                    };
                    let Some(expr) = assign.expr.as_ref() else {
                        continue;
                    };
                    // Not an element or a field of the variable, like `sql[1] := ...`.
                    if !expr
                        .assignment()
                        .is_some_and(|(target, _)| Identifier::new(target).name() == *name)
                    {
                        continue;
                    }
                    expr
                }
                _ => continue,
            };
            if value.string_constant().is_some() {
                traced.push((std::ptr::from_ref(value) as usize, index, value));
            }
        }
        // A value that several statements run would repeat each finding in it where it is
        // written, so none of them is traced.
        traced.sort_unstable_by_key(|(address, index, _)| (*address, *index));
        for group in traced.chunk_by(|(a, _, _), (b, _, _)| a == b) {
            if let [(_, index, value)] = group
                && let Some(traced) = values.get_mut(*index)
            {
                *traced = Some(value);
            }
        }
        values
    }

    /// Adds the statements of dynamic SQL of the statements whose
    /// [`StatementLocation::dynamic_value`] is `expr`, an expression found at `start` of the
    /// body's value, to `located`, by the statement's index, see [`Self::dynamic_sql`].
    /// `by_value` are the statements by the address of their value, sorted.
    ///
    /// Takes O(log statements), and the cost of [`Self::dynamic_sql`] for a value.
    fn locate_dynamic_sql(
        &self,
        expr: &PLpgSqlExpr,
        start: TextSize,
        by_value: &[(usize, usize)],
        located: &mut Vec<(usize, Vec<EmbeddedStatement>)>,
    ) {
        let address = std::ptr::from_ref(expr) as usize;
        let first = by_value.partition_point(|(value, _)| *value < address);
        let statements = by_value
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|(value, _)| *value == address);
        let mut sql = None;
        for &(_, index) in statements {
            let sql = sql.get_or_insert_with(|| {
                self.found_at(&expr.query, start)
                    .map(|found| self.dynamic_sql(expr, &found))
                    .unwrap_or_default()
            });
            located.push((index, sql.clone()));
        }
    }

    /// The statements of the SQL that `query`, the value of the dynamic SQL of a statement,
    /// `found` in the body, stands for, if it is a single string constant, see
    /// [`EmbeddedKind::PlpgsqlDynamicStatement`]: the query of the statement, or the value of
    /// an assignment or the default of a variable, see [`StatementLocation::dynamic_value`]. The
    /// offsets map through the escapes of the constant and those of the body.
    ///
    /// Cost: a scan and a parse of the query, and a parse of its SQL.
    fn dynamic_sql(&self, query: &PLpgSqlExpr, found: &Found) -> Vec<EmbeddedStatement> {
        let (Some(value), Some(text)) = (query.string_constant(), query.value()) else {
            return Vec::new();
        };
        // The value of an assignment, the end of its query.
        let Some(start) = found.range.end().checked_sub(TextSize::of(text)) else {
            return Vec::new();
        };
        let first = self.split.token_index(start.max(found.range.start()));
        let last = self.split.token_index(found.range.end());
        let tokens: Vec<usize> = (first..last).filter(|&i| !self.is_comment(i)).collect();
        let (string, unicode_escape) = match tokens.as_slice() {
            [string] => (*string, None),
            // `U&'...' UESCAPE '!'`.
            [string, rest @ ..] => {
                let escape = Identifier::unicode_escape(rest.iter().map(|&i| {
                    let text = self.token_text(i);
                    let kind = match self.split.tokens.get(i).map(|token| token.kind) {
                        _ if text.eq_ignore_ascii_case("uescape") => Token::Uescape,
                        Some(SyntaxKind::STRING) => Token::Sconst,
                        _ => Token::Nul,
                    };
                    (kind, text)
                }));
                (*string, escape.and_then(|escape| u8::try_from(escape).ok()))
            }
            [] => return Vec::new(),
        };
        let Some(token) = self.split.tokens.get(string) else {
            return Vec::new();
        };
        // `U&'...'`, which the lexer doesn't tell apart from other prefixed strings.
        let unicode = self
            .token_text(string)
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("u&"));
        let unicode_escape = unicode.then(|| unicode_escape.unwrap_or(b'\\'));
        let Some(constant) = string_constant(&value, token.range, &self.value, unicode_escape)
        else {
            return Vec::new();
        };
        constant
            .statement_ranges()
            .into_iter()
            .map(|range| {
                let found = Found {
                    range: constant.offsets.range_to_source(range) + constant.range.start(),
                    replaced: constant.offsets.slice(range).escapes().to_vec(),
                };
                let sql = value
                    .get(std::ops::Range::<usize>::from(range))
                    .unwrap_or_default();
                self.embedded(sql, found, EmbeddedKind::PlpgsqlDynamicStatement)
            })
            .collect()
    }

    /// The expression `found` in the statement.
    fn embedded(&self, query: &str, found: Found, kind: EmbeddedKind) -> EmbeddedStatement {
        let offsets = self.offsets.slice_replaced(found.range, &found.replaced);
        let range = self.to_statement(found.range);
        debug_assert_eq!(
            offsets.to_source(TextSize::of(query)),
            range.len(),
            "the query of {range:?} maps to its source"
        );
        EmbeddedStatement {
            sql: query.to_owned(),
            range,
            offsets,
            kind,
        }
    }
}

impl PlpgsqlBody {
    /// The word at `offset` of the statement where the body names PL/pgSQL rather than SQL: the
    /// start of a statement or the type of a declaration, see [`PlpgsqlSplit::slot_at`]. The
    /// word, or the empty word the cursor types, is a statement of the body, so that a
    /// completion replaces it.
    ///
    /// Takes O(log tokens + log pieces + depth + declarations): the body was split once, by
    /// [`Self::of`].
    pub fn slot_at(&self, offset: TextSize) -> Option<(EmbeddedStatement, PlpgsqlSlot)> {
        if !self.range.contains_inclusive(offset) {
            return None;
        }
        let at = self.offsets.to_statement(offset - self.range.start());
        let (slot, word) = self.split.slot_at(at)?;
        let text = self.value.get(std::ops::Range::<usize>::from(word))?;
        let found = Found {
            range: word,
            replaced: Vec::new(),
        };
        Some((
            self.embedded(text, found, EmbeddedKind::PlpgsqlStatement),
            slot,
        ))
    }

    /// The statement or expression at `offset` of the statement, in a body that libpg_query
    /// doesn't compile, like while a statement is typed, and the variables declared before it,
    /// read from the pieces of its split, see [`PlpgsqlSplit`]. The piece at `offset` is a query, read
    /// as it is, or an expression, read as `SELECT <expression>`. The variables are those of
    /// the blocks around it that their `DECLARE` sections declare before it, and the variables
    /// of the integer `FOR` loops whose body it is in.
    ///
    /// `None` if `offset` isn't in the body, or is in a comment, in a keyword or in a piece
    /// without SQL, like between statements or in a declaration without a default.
    ///
    /// Takes O(log tokens + blocks × declarations), the blocks around the statement: the body was
    /// split once, by [`Self::of`].
    pub fn uncompiled_at(&self, offset: TextSize) -> Option<UncompiledStatement> {
        if !self.range.contains_inclusive(offset) {
            return None;
        }
        let at = self.offsets.to_statement(offset - self.range.start());
        let split = &self.split;
        // In a comment. A `--` comment ends before its newline, so its end is in it too.
        let index = split.tokens.partition_point(|token| token.range.end() < at);
        if split.tokens.get(index).is_some_and(|token| {
            token.is_comment()
                && token.range.start() < at
                && (at < token.range.end()
                    || self
                        .value
                        .get(std::ops::Range::<usize>::from(token.range))
                        .is_some_and(|text| text.starts_with("--")))
        }) {
            return None;
        }

        let index = split.piece_at(at)?;
        let piece = split.pieces.get(index)?;
        let is_expression = match piece.kind {
            PlpgsqlPieceKind::Expression => true,
            PlpgsqlPieceKind::Query => false,
            _ => return None,
        };
        let query = self
            .value
            .get(std::ops::Range::<usize>::from(piece.range))?;
        // An empty piece starts after the space after the token before it. Its statement starts
        // at the end of that token, like a statement of the document ends before the space after
        // it, so a cursor after the space is ready to write the next token for the completions.
        // That token is punctuation or a PL/pgSQL keyword, which ends in no Unicode whitespace,
        // so `trim_end` stops at it like Postgres' whitespace would.
        let range = if piece.range.is_empty() {
            let before = self
                .value
                .get(..usize::from(piece.range.start()))?
                .trim_end();
            TextRange::empty(TextSize::of(before))
        } else {
            piece.range
        };
        let found = Found {
            range,
            replaced: Vec::new(),
        };
        let statement = if is_expression {
            self.embedded(query, found, EmbeddedKind::PlpgsqlExpression)
                .into_select(query)
        } else {
            self.embedded(query, found, EmbeddedKind::PlpgsqlStatement)
        };

        // The blocks and loops around the piece, outermost last, each with the piece in it that
        // the piece at `offset` is in.
        let mut scopes = Vec::new();
        let mut inner = index;
        for outer in split.ancestors(index) {
            match split.pieces.get(outer).map(|piece| piece.kind) {
                Some(PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block)) => {
                    scopes.push(outer);
                }
                // The variable of a `FOR` loop is in scope in its body, not in its bounds.
                Some(PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::For))
                    if split.pieces.get(inner).is_some_and(|piece| {
                        matches!(piece.kind, PlpgsqlPieceKind::Statement(_))
                    }) =>
                {
                    scopes.push(outer);
                }
                _ => {}
            }
            inner = outer;
        }
        // The name in the `<<label>>` right before a block or loop.
        let label_of = |scope: usize| {
            let statement = split.pieces.get(scope)?;
            let label = split.pieces.get(scope.checked_sub(1)?).filter(|label| {
                label.kind == PlpgsqlPieceKind::Label && label.parent == statement.parent
            })?;
            let name = self.skip_comments(
                split.token_index(label.range.start()) + 1,
                split.token_index(label.range.end()),
            )?;
            self.is_word(name)
                .then(|| Identifier::new(self.token_text(name)).name())
        };
        let labels = scopes.iter().rev().map(|&scope| label_of(scope)).collect();
        let blocks = scopes
            .into_iter()
            .rev()
            .map(|scope| {
                split
                    .declarations
                    .iter()
                    .filter(|declaration| {
                        let declared_by = split.pieces.get(declaration.piece);
                        match declaration.kind {
                            PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::Cursor => {
                                declared_by.is_some_and(|declared_by| {
                                    declared_by.parent == Some(scope)
                                        && declared_by.range.end() <= piece.range.start()
                                })
                            }
                            PlpgsqlDeclarationKind::LoopVariable => declaration.piece == scope,
                            PlpgsqlDeclarationKind::Alias
                            | PlpgsqlDeclarationKind::CursorArgument => false,
                        }
                    })
                    .filter_map(|declaration| {
                        let text = |range: TextRange| {
                            self.value
                                .get(std::ops::Range::<usize>::from(range))
                                .map(str::to_owned)
                        };
                        Some(DeclaredVariable {
                            name: Identifier::new(&text(declaration.name)?).name(),
                            type_name: match declaration.kind {
                                PlpgsqlDeclarationKind::LoopVariable => Some("integer".to_owned()),
                                _ => declaration.data_type.and_then(text),
                            },
                        })
                    })
                    .collect()
            })
            .collect();
        Some(UncompiledStatement {
            statement,
            blocks,
            labels,
        })
    }
}

#[cfg(feature = "testing")]
impl PlpgsqlBody {
    /// The expressions of `locations` whose text in the body isn't their query, each with the
    /// text: the oracle of [`Self::locate`]. The text of an expression is its query, except for
    /// the parts that PL/pgSQL rewrites, see the module documentation. The text of an argument of
    /// a cursor is its value, a part of the arguments' query.
    pub fn misplaced<'l>(&self, locations: &'l PlpgsqlLocations<'_>) -> Vec<(&'l str, String)> {
        let expressions = locations
            .variables
            .iter()
            .flat_map(|variable| &variable.expressions)
            .chain(
                locations
                    .statements
                    .iter()
                    .flat_map(|stmt| &stmt.expressions),
            )
            .filter_map(|expression| {
                let statement = expression.statement.as_ref()?;
                let text = self.value_text(statement.range);
                let query = expression.expr.query.as_str();
                (!Self::is_copy(query, text)).then(|| (query, text.to_owned()))
            });
        let arguments = locations.statements.iter().flat_map(|stmt| {
            let query = stmt
                .stmt
                .cursor_arguments()
                .map_or("", |arguments| arguments.query.as_str());
            stmt.arguments.iter().filter_map(move |argument| {
                let text = self.value_text(argument.range);
                let placed =
                    argument.sql.strip_prefix("SELECT ") == Some(text) && query.contains(text);
                (!placed).then(|| (query, text.to_owned()))
            })
        });
        expressions.chain(arguments).collect()
    }

    /// The text in the body's value of `range` of the statement.
    fn value_text(&self, range: TextRange) -> &str {
        let start = self
            .offsets
            .to_statement(range.start() - self.range.start());
        let end = self.offsets.to_statement(range.end() - self.range.start());
        self.text(TextRange::new(start, end))
    }

    /// Whether `query` is the query that PL/pgSQL makes of `text`.
    fn is_copy(query: &str, text: &str) -> bool {
        let query = query
            .strip_prefix('"')
            .and_then(|rest| rest.strip_prefix(CASE_VARIABLE_PREFIX))
            .and_then(|rest| rest.split_once("\" IN ("))
            .and_then(|(_, values)| values.strip_suffix(')'))
            .unwrap_or(query);
        let (query, text) = match (query.strip_prefix("SELECT"), text.get(.."perform".len())) {
            (Some(rest), Some(perform)) if perform.eq_ignore_ascii_case("perform") => {
                (rest, text.get("perform".len()..).unwrap_or_default())
            }
            _ => (query, text),
        };
        if query.len() != text.len() {
            return false;
        }
        // The bytes that differ are the `INTO target` of the text, which the query blanks.
        let differ = |(q, t): (&u8, &u8)| q != t;
        let pairs = || query.as_bytes().iter().zip(text.as_bytes());
        let Some(first) = pairs().position(differ) else {
            return true;
        };
        let last = pairs().rposition(differ).unwrap_or(first);
        query
            .as_bytes()
            .get(first..=last)
            .is_some_and(|blank| blank.iter().all(|b| *b == b' '))
            && text
                .get(first..first + "into".len())
                .is_some_and(|into| into.eq_ignore_ascii_case("into"))
    }
}

#[cfg(test)]
mod tests {
    use pgls_query::protobuf::p_lpg_sql_datum::Node as Datum;
    use pgls_text_size::TextSize;

    use super::{PlpgsqlBody, PlpgsqlLocations};

    /// The body of the one statement of `sql`, and the parse tree of its function.
    fn parse(sql: &str) -> (PlpgsqlBody, pgls_query::protobuf::PLpgSqlFunction) {
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).expect("a PL/pgSQL body");
        let function = body.function().expect("a function that compiles").clone();
        (body, function)
    }

    /// The text of each statement, and of each of its expressions, `-` where there is none. The
    /// arguments of a cursor stand for their expression.
    fn statements(sql: &str) -> Vec<(String, Vec<String>)> {
        let (body, function) = parse(sql);
        let text = |range: Option<pgls_text_size::TextRange>| {
            range.map_or("-".to_string(), |range| sql[range].to_string())
        };
        body.locate(&function)
            .statements
            .into_iter()
            .map(|stmt| {
                let arguments = stmt.stmt.cursor_arguments();
                (
                    text(stmt.range),
                    stmt.expressions
                        .iter()
                        .flat_map(|expr| {
                            if arguments.is_some_and(|arguments| std::ptr::eq(expr.expr, arguments))
                            {
                                stmt.arguments.iter().map(|s| text(Some(s.range))).collect()
                            } else {
                                vec![text(expr.statement.as_ref().map(|s| s.range))]
                            }
                        })
                        .collect(),
                )
            })
            .collect()
    }

    /// Each expression of the function is found by its address, at the location that has it.
    /// Postgres rejects a function with both a string body and a `BEGIN ATOMIC` or `RETURN` body,
    /// whose tree has no string body, see [`pgls_query::NodeEnum::string_body`].
    #[test]
    fn a_function_with_a_sql_body_has_no_plpgsql_body() {
        for sql in [
            "create function f() returns int language plpgsql as ' begin return 1; end' return 1",
            "create function f() returns int language plpgsql as ' begin return 1; end' begin atomic select 1; end",
        ] {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
            assert_eq!(ast.string_body(), None, "{sql}");
            assert!(PlpgsqlBody::of(&ast, sql).is_none(), "{sql}");
        }
    }

    #[test]
    fn finds_the_location_of_an_expression() {
        let sql = "create function f(a int) returns int language plpgsql as $$
declare
  x int := a + 1;
  c cursor (k int) for select k;
begin
  open c(1);
  if x > 0 then
    x := x * 2;
  end if;
  return x;
end $$";
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let found: Vec<_> = function
            .expressions()
            .map(|expr| locations.expression(expr).map(|stmt| &sql[stmt.range]))
            .collect();
        // `RETURN x` returns the variable, without an expression. The arguments of a cursor are
        // found one by one.
        assert_eq!(
            found,
            [
                Some("a + 1"),
                Some("select k"),
                None,
                Some("x > 0"),
                Some("x := x * 2"),
            ]
        );
        let arguments: Vec<_> = function
            .expressions()
            .flat_map(|expr| locations.arguments(expr))
            .map(|argument| &sql[argument.range])
            .collect();
        assert_eq!(arguments, ["1"]);
        let other = pgls_query::protobuf::PLpgSqlExpr::default();
        assert_eq!(locations.expression(&other), None);
    }

    /// The arguments of each statement that passes some to a cursor, as their query and their
    /// text, in source order.
    fn arguments(sql: &str) -> Vec<Vec<(String, String)>> {
        let (body, function) = parse(sql);
        body.locate(&function)
            .statements
            .iter()
            .filter(|stmt| stmt.stmt.cursor_arguments().is_some())
            .map(|stmt| {
                stmt.arguments
                    .iter()
                    .map(|argument| (argument.sql.clone(), sql[argument.range].to_string()))
                    .collect()
            })
            .collect()
    }

    fn owned_arguments(statements: &[&[(&str, &str)]]) -> Vec<Vec<(String, String)>> {
        statements
            .iter()
            .map(|arguments| {
                arguments
                    .iter()
                    .map(|(query, text)| (query.to_string(), text.to_string()))
                    .collect()
            })
            .collect()
    }

    /// PL/pgSQL checks the value of each argument of a cursor like any other expression, and
    /// builds the query of the arguments from their texts, in the order of the cursor's
    /// parameters. Each argument is found as a `SELECT` of its value, in source order, also where
    /// it names its parameter out of their order.
    #[test]
    fn locates_the_arguments_of_cursors() {
        let sql = "create function f(a int) returns void language plpgsql as $$
declare
  c cursor (x int, \"Y\" text) for select x, \"Y\";
begin
  open c(a + 1 /* one */ , 'b,c');
  close c;
  open c(x := a, \"Y\" => (select 'd'));
  close c;
  for r in c( -- first
      a, \"Y\" := 'e') loop end loop;
  open c(\"Y\" => 'f', x := 2);
  close c;
  open c(\"Y\" := a::text, x => a);
end $$";
        assert_eq!(
            arguments(sql),
            owned_arguments(&[
                &[("SELECT a + 1", "a + 1"), ("SELECT 'b,c'", "'b,c'")],
                &[("SELECT a", "a"), ("SELECT (select 'd')", "(select 'd')")],
                &[("SELECT a", "a"), ("SELECT 'e'", "'e'")],
                &[("SELECT 'f'", "'f'"), ("SELECT 2", "2")],
                &[("SELECT a::text", "a::text"), ("SELECT a", "a")],
            ])
        );
    }

    /// The commas in brackets belong to a value, and PL/pgSQL doesn't know the keywords of SQL that
    /// name a parameter.
    #[test]
    fn locates_cursor_arguments_with_brackets_and_keywords() {
        let sql = "create function f() returns void language plpgsql as $$
declare
  c cursor (name int[], value int) for select name, value;
begin
  open c(array[2, 3], 1 + now());
  close c;
  open c(value => 1, name => array[[1, 2], [3, 4]]);
  close c;
  open c(VALUE := (array[1, 2])[1], name := '{}');
end $$";
        assert_eq!(
            arguments(sql),
            owned_arguments(&[
                &[
                    ("SELECT array[2, 3]", "array[2, 3]"),
                    ("SELECT 1 + now()", "1 + now()")
                ],
                &[
                    ("SELECT 1", "1"),
                    ("SELECT array[[1, 2], [3, 4]]", "array[[1, 2], [3, 4]]")
                ],
                &[
                    ("SELECT (array[1, 2])[1]", "(array[1, 2])[1]"),
                    ("SELECT '{}'", "'{}'")
                ],
            ])
        );
    }

    /// The arguments of a cursor in a body that escapes its quotes.
    #[test]
    fn locates_the_arguments_of_cursors_in_a_quoted_body() {
        let sql = "create function f() returns void language plpgsql as '
declare
  c cursor (x text, y int) for select x;
begin
  open c(y := 1, x := ''it''''s'');
end'";
        assert_eq!(
            arguments(sql),
            owned_arguments(&[&[("SELECT 1", "1"), ("SELECT 'it''s'", "''it''''s''")]])
        );
    }

    /// The expressions that were found, as their query and their text.
    fn expressions(sql: &str) -> Vec<(String, String)> {
        let (body, function) = parse(sql);
        let PlpgsqlLocations {
            statements,
            variables,
            ..
        } = body.locate(&function);
        variables
            .iter()
            .flat_map(|variable| &variable.expressions)
            .chain(statements.iter().flat_map(|stmt| &stmt.expressions))
            .filter_map(|expr| expr.statement.as_ref())
            .map(|expr| (expr.sql.clone(), sql[expr.range].to_string()))
            .collect()
    }

    fn owned(pairs: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        pairs
            .iter()
            .map(|(stmt, exprs)| {
                (
                    stmt.to_string(),
                    exprs.iter().map(|expr| expr.to_string()).collect(),
                )
            })
            .collect()
    }

    /// The text of each statement up to where [`PlpgsqlBody::statement_ends`] ends it, `-` where
    /// it isn't known.
    fn statement_texts(sql: &str) -> Vec<String> {
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let ends = body.statement_ends(&function, &locations);
        locations
            .statements
            .iter()
            .zip(ends)
            .map(|(location, end)| match (location.range, end) {
                (Some(range), Some(end)) => sql[range.start().into()..end.into()].to_string(),
                _ => "-".to_string(),
            })
            .collect()
    }

    #[test]
    fn statements_with_a_body_end_after_their_end() {
        let sql = "create function f(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    <<outer_loop>> loop
      exit when a > (case when a > 1 then 1 else 2 end);
    end loop outer_loop;
  elsif a < 0 then
  else
    begin
      a := 1;
    exception when others then
    end;
  end if;
  return a;
end $$";
        assert_eq!(
            statement_texts(sql),
            [
                "if a > 0 then
    <<outer_loop>> loop
      exit when a > (case when a > 1 then 1 else 2 end);
    end loop outer_loop;
  elsif a < 0 then
  else
    begin
      a := 1;
    exception when others then
    end;
  end if;",
                "loop
      exit when a > (case when a > 1 then 1 else 2 end);
    end loop outer_loop;",
                "exit when a > (case when a > 1 then 1 else 2 end);",
                "begin
      a := 1;
    exception when others then
    end;",
                "a := 1;",
                "return a;",
            ]
        );
    }

    #[test]
    fn the_block_of_the_function_ends_without_a_semicolon() {
        // PL/pgSQL nests a block with exception handlers in one of its own, with a `RETURN` that
        // has no range.
        let sql = "create function f() returns void language plpgsql as $$
begin
  perform 1;
exception when others then
end $$";
        assert_eq!(
            statement_texts(sql),
            [
                "begin
  perform 1;
exception when others then
end",
                "perform 1;",
                "-",
            ]
        );
    }

    #[test]
    fn locates_statements_and_expressions() {
        let sql = "create function f(a int) returns int language plpgsql as $$
declare
  x int := a + 1;
begin
  x := x * 2;
  if x > 10 then
    return x;
  elsif x < 0 then
    raise notice 'negative: %', x;
  else
    perform pg_sleep(0);
  end if;
  return 0;
end $$";
        assert_eq!(
            statements(sql),
            owned(&[
                ("x := x * 2;", &["x := x * 2"]),
                ("if x > 10 then", &["x > 10", "x < 0"]),
                // A variable is returned by its number, without an expression.
                ("return x;", &[]),
                ("raise notice 'negative: %', x;", &["x"]),
                ("perform pg_sleep(0);", &["perform pg_sleep(0)"]),
                ("return 0;", &["0"]),
            ])
        );
        // `PERFORM` is `SELECT` in the query.
        assert!(
            expressions(sql).contains(&("SELECT pg_sleep(0)".into(), "perform pg_sleep(0)".into()))
        );
        // Expressions are `SELECT`s of their value, and assignments lose their target.
        assert_eq!(expressions(sql)[0], ("SELECT a + 1".into(), "a + 1".into()));
        assert_eq!(
            expressions(sql)[1],
            ("SELECT  x * 2".into(), "x := x * 2".into())
        );
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let assignment = locations.statements[0].expressions[0]
            .statement
            .as_ref()
            .unwrap();
        let source = &sql[assignment.range];
        // `SELECT ` stands for the target and the `:=`, the value maps to itself.
        let value = TextSize::of("SELECT  ");
        assert_eq!(
            &source[usize::from(assignment.offsets.to_source(value))..],
            "x * 2"
        );
        assert_eq!(assignment.offsets.to_source(TextSize::from(3)), 0.into());
        assert_eq!(
            assignment.offsets.to_statement(TextSize::of("x := x")),
            TextSize::of("SELECT  x")
        );
        assert!(!assignment.offsets.is_verbatim());
    }

    #[test]
    fn finds_the_same_text_twice_on_a_line() {
        let sql = "do $$ declare x int := 0; begin x := x + 1; x := x + 1; if x > 1 then x := x + 1; end if; end $$";
        assert_eq!(
            statements(sql),
            owned(&[
                ("x := x + 1;", &["x := x + 1"]),
                ("x := x + 1;", &["x := x + 1"]),
                ("if x > 1 then", &["x > 1"]),
                ("x := x + 1;", &["x := x + 1"]),
                ("-", &[]),
            ])
        );
        let (body, function) = parse(sql);
        let starts: Vec<usize> = body
            .locate(&function)
            .statements
            .iter()
            .filter_map(|stmt| stmt.range)
            .map(|range| range.start().into())
            .collect();
        assert!(starts.is_sorted() && starts.windows(2).all(|w| w[0] != w[1]));
    }

    #[test]
    fn maps_the_into_target_and_multi_line_queries() {
        let sql = "create function f() returns int language plpgsql as $$
declare n int;
begin
  select count(*)
    into strict n
    from t   -- all of them
   where a > 0;
  select 1 from t into n;
  return n;
end $$";
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let select = locations.statements[0].expressions[0]
            .statement
            .as_ref()
            .unwrap();
        assert_eq!(
            &sql[select.range],
            "select count(*)\n    into strict n\n    from t   -- all of them\n   where a > 0"
        );
        // The target and the whitespace up to the next token are blanked.
        let blanked = format!(
            "count(*)\n{}from t",
            " ".repeat(4 + "into strict n\n    ".len())
        );
        assert!(select.sql.contains(&blanked), "{:?}", select.sql);
        // Offsets after the blanked target are the same in the query and the source.
        let from = TextSize::try_from(select.sql.find("from").unwrap()).unwrap();
        assert_eq!(
            &sql[select.range][usize::from(select.offsets.to_source(from))..][..4],
            "from"
        );
        assert!(!select.offsets.is_verbatim());
        assert_eq!(
            locations.statements[0].range.map(|range| &sql[range]),
            Some(
                "select count(*)\n    into strict n\n    from t   -- all of them\n   where a > 0;"
            )
        );
        // A target at the end isn't part of the query.
        assert_eq!(
            expressions(sql)[1],
            ("select 1 from t".into(), "select 1 from t".into())
        );
    }

    /// The SQL of each statement of constant dynamic SQL, and its text in `sql`.
    fn dynamic_sql(sql: &str) -> Vec<(String, String)> {
        let (body, function) = parse(sql);
        body.locate(&function)
            .statements
            .into_iter()
            .flat_map(|stmt| stmt.dynamic_sql)
            .map(|stmt| {
                assert_eq!(
                    stmt.kind,
                    crate::function_body::EmbeddedKind::PlpgsqlDynamicStatement
                );
                (stmt.sql, sql[stmt.range].to_owned())
            })
            .collect()
    }

    #[test]
    fn locates_constant_dynamic_sql() {
        let sql = r"create function f(n int) returns setof int language plpgsql as $f$
declare r record; c refcursor;
begin
  execute 'select 1; select ''a''' using n;
  for r in execute E'select \'b\\\'' loop end loop;
  return query execute $q$select 'c'$q$;
  open c for execute U&'select !0064' uescape '!';
  execute 'select '
    'e' -- continued
    'f';
  execute 'select ' || n;
  execute format('select %s', n);
end $f$";
        assert_eq!(
            dynamic_sql(sql),
            [
                ("select 1;".into(), "select 1;".into()),
                ("select 'a'".into(), "select ''a''".into()),
                (r"select 'b\'".into(), r"select \'b\\\'".into()),
                ("select 'c'".into(), "select 'c'".into()),
                ("select d".into(), "select !0064".into()),
                (
                    "select ef".into(),
                    "select '\n    'e' -- continued\n    'f".into()
                ),
            ]
        );

        // The quotes of the constant are doubled again in a quoted body.
        let sql = "create function f() returns void language plpgsql as 'begin execute ''select ''''a'''', b''; end'";
        assert_eq!(
            dynamic_sql(sql),
            [("select 'a', b".into(), "select ''''a'''', b".into())]
        );
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let stmt = &locations.statements[0].dynamic_sql[0];
        let b = TextSize::of("select 'a', ");
        assert_eq!(
            &sql[stmt.range][usize::from(stmt.offsets.to_source(b))..],
            "b"
        );
    }

    /// The SQL of the dynamic SQL of each statement that runs some, if it is certainly a string
    /// constant, see [`StatementLocation::dynamic_value`](super::StatementLocation::dynamic_value).
    fn dynamic_values(sql: &str) -> Vec<Option<String>> {
        let (body, function) = parse(sql);
        body.locate(&function)
            .statements
            .into_iter()
            .filter(|stmt| stmt.stmt.dynamic_query().is_some() && stmt.stmt.lineno() > 0)
            .map(|stmt| stmt.dynamic_value.and_then(|value| value.string_constant()))
            .collect()
    }

    #[test]
    fn locates_the_constant_value_of_a_variable() {
        let sql = r"create function f(p text) returns setof int language plpgsql as $f$
declare
  r record;
  d text := 'select 1';
  k constant text := 'select 2';
  a text;
begin
  a := 'select ''a''';
  execute d;
  return query execute k;
  for r in execute a loop end loop;
end $f$";
        assert_eq!(
            dynamic_values(sql),
            [
                Some("select 1".into()),
                Some("select 2".into()),
                Some("select 'a'".into())
            ]
        );
        // Each statement is in the constant, where it is written.
        assert_eq!(
            dynamic_sql(sql),
            [
                ("select 1".into(), "select 1".into()),
                ("select 2".into(), "select 2".into()),
                ("select 'a'".into(), "select ''a''".into()),
            ]
        );
    }

    #[test]
    fn traces_only_certain_values() {
        let values = |declare: &str, body: &str| {
            dynamic_values(&format!(
                "create function f(p text, n int) returns void language plpgsql as $f$
declare {declare}
begin
{body}
end $f$"
            ))
        };
        // The one assignment, before the statement in its list or around it.
        assert_eq!(
            values(
                "s text;",
                "s := 'select 1';\nif n > 0 then\n execute s;\nend if;"
            ),
            [Some("select 1".into())]
        );
        // Two values, or a value on some paths only.
        for (declare, body) in [
            ("s text := 'select 1';", "s := 'select 2';\nexecute s;"),
            ("s text;", "s := 'select 1';\ns := 'select 2';\nexecute s;"),
            (
                "s text;",
                "if n > 0 then\n s := 'select 1';\nend if;\nexecute s;",
            ),
            ("s text;", "execute s;\ns := 'select 1';"),
            ("s text;", "loop\n execute s;\n s := 'select 1';\nend loop;"),
            (
                "s text;",
                "begin\n s := 'select 1';\nexception when others then\n execute s;\nend;",
            ),
            // A target of `INTO`, a loop variable, a `CALL` that may assign it.
            ("s text := 'select 1';", "select 'x' into s;\nexecute s;"),
            ("s text := 'select 1';", "call p(s);\nexecute s;"),
            (
                "s text;",
                "s := 'select 1';\nget diagnostics s = row_count;\nexecute s;",
            ),
            // Not a constant.
            ("s text;", "s := 'select ' || n;\nexecute s;"),
            ("s text := p;", "execute s;"),
            // A parameter, or a name of several variables.
            ("", "execute p;"),
            (
                "s text := 'select 1';",
                "declare s text; begin execute s; end;",
            ),
            (
                "s text := 'select 1';",
                "declare t alias for s; s alias for p; begin execute s; end;",
            ),
            // A type that changes the string, or may reject it.
            ("s varchar(4) := 'select 1';", "execute s;"),
            ("s varchar := 'select 1';", "execute s;"),
            ("s char(10) := 'select 1';", "execute s;"),
            ("s name := 'select 1';", "execute s;"),
            // A value that two statements run.
            ("s text := 'select 1';", "execute s;\nexecute s;"),
            // Not only the variable, or out of the block that declares it.
            ("s text := 'select 1';", "execute s || '';"),
            (
                "",
                "declare s text := 'select 1'; begin null; end;\nexecute s;",
            ),
        ] {
            let values = values(declare, body);
            assert!(
                !values.is_empty() && values.iter().all(Option::is_none),
                "{declare} {body}: {values:?}"
            );
        }
        // A default that the block assigns each time control enters it.
        assert_eq!(
            values(
                "",
                "loop\n declare s text := 'select 1';\n begin\n  execute s;\n end;\nend loop;"
            ),
            [Some("select 1".into())]
        );
    }

    #[test]
    fn maps_escaped_bodies() {
        let sql = "create function f(a text) returns text language plpgsql as 'begin
  raise notice ''it''''s %'', a;
  return a || ''b'';
end'";
        assert_eq!(
            expressions(sql),
            [
                ("SELECT a".into(), "a".into()),
                ("SELECT a || 'b'".into(), "a || ''b''".into()),
            ]
        );
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let ret = locations.statements[1].expressions[0]
            .statement
            .as_ref()
            .unwrap();
        let b = TextSize::of("SELECT a || '");
        assert_eq!(
            &sql[ret.range][usize::from(ret.offsets.to_source(b))..],
            "b''"
        );

        let sql = "create function f(a text) returns text language plpgsql as E'begin\\n  return a || \\'\\\\n\\';\\nend'";
        assert_eq!(
            expressions(sql),
            [("SELECT a || '\\n'".into(), "a || \\'\\\\n\\'".into())]
        );
        assert_eq!(statements(sql)[0].0, "return a || \\'\\\\n\\';");

        let sql =
            "create function f() returns int language plpgsql as $body$ begin return 1; end $body$";
        assert_eq!(expressions(sql), [("SELECT 1".into(), "1".into())]);
    }

    #[test]
    fn finds_the_end_of_the_block() {
        // The `END` and what follows it.
        for (sql, end) in [
            (
                "create function f() returns int language plpgsql as $$ begin if true then null; end if; end $$",
                "end $$",
            ),
            (
                "create function f() returns int language plpgsql as $$ <<b>> begin null; END b; -- end\n $$",
                "END b; -- end\n $$",
            ),
            (
                "do 'begin raise notice ''end''; end; /* end */'",
                "end; /* end */'",
            ),
        ] {
            let (body, _) = parse(sql);
            let range = body.end().unwrap();
            assert_eq!(&sql[range], &end[..3], "{sql}");
            assert_eq!(&sql[usize::from(range.start())..], end, "{sql}");
        }
    }

    #[test]
    fn finds_the_head_of_the_body() {
        for (sql, head) in [
            (
                "create function f() returns int language plpgsql as $$\n  begin return 1; end $$",
                "begin",
            ),
            (
                "create function f() returns int language plpgsql as $$ -- f\n declare a int; begin return a; end $$",
                "-- f\n declare",
            ),
            ("do '/* x */ <<b>> begin null; end'", "/* x */ <<"),
        ] {
            let (body, _) = parse(sql);
            assert_eq!(&sql[body.head().unwrap()], head, "{sql}");
        }
    }

    #[test]
    fn finds_labels_by_their_name() {
        let sql = r#"do $$ <<"Outer">>
declare x int;
begin
  <<Inner>>loop exit inner; end loop;
  << "User" >> for i in 1..2 loop null; end loop;
end $$"#;
        let (body, _) = parse(sql);
        let end = TextSize::of(sql);
        let label = |name| body.label_before(end, name).map(|range| &sql[range]);
        assert_eq!(label("Outer"), Some(r#"<<"Outer">>"#));
        assert_eq!(label("outer"), None);
        assert_eq!(label("inner"), Some("<<Inner>>"));
        assert_eq!(label("User"), Some(r#"<< "User" >>"#));
    }

    #[test]
    fn counts_lines_at_newlines_only() {
        // A lone `\r` doesn't end a line for PL/pgSQL, `\r\n` does.
        let sql = "create function f() returns int language plpgsql as $$\r\nbegin\r  perform 1;\r\n  return 2;\r\nend $$";
        assert_eq!(
            statements(sql),
            owned(&[("perform 1;", &["perform 1"]), ("return 2;", &["2"]),])
        );
    }

    #[test]
    fn walks_nested_blocks_exception_handlers_and_cases() {
        let sql = "create function f(a int) returns text language plpgsql as $$
begin
  begin
    case a
      when 1, 2 then return 'small';
      when 3 then return 'three';
      else null;
    end case;
    case when a > 9 then return 'big'; end case;
  exception
    when division_by_zero then
      raise notice 'caught';
  end;
  for i in reverse 10..a by 2 loop
    exit when i = a;
  end loop;
  return 'other';
exception when others then
  return sqlerrm;
end $$";
        assert_eq!(
            statements(sql),
            owned(&[
                ("begin", &[]),
                ("case a", &["a", "1, 2", "3"]),
                ("return 'small';", &["'small'"]),
                ("return 'three';", &["'three'"]),
                ("case", &["a > 9"]),
                ("return 'big';", &["'big'"]),
                ("raise notice 'caught';", &[]),
                ("for i in reverse 10..a by 2 loop", &["10", "a", "2"]),
                ("exit when i = a;", &["i = a"]),
                ("return 'other';", &["'other'"]),
                ("return sqlerrm;", &[]),
            ])
        );
        // The values of a `WHEN` are compared to the test expression in the query.
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let when = locations.statements[1].expressions[1]
            .statement
            .as_ref()
            .unwrap();
        assert!(when.sql.ends_with("\" IN (1, 2)"), "{}", when.sql);
        let two = TextSize::try_from(when.sql.rfind('2').unwrap()).unwrap();
        assert_eq!(usize::from(when.offsets.to_source(two)), 3);
    }

    #[test]
    fn locates_variables() {
        let sql = "create function f(a int) returns void language plpgsql as $$
declare
  ä int := a;  \"Big\" text default 'x';
  c cursor (k int) for select k;
begin
  open c(1);
  for r in c(2) loop end loop;
  for j in 1..ä loop end loop;
end $$";
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let variables: Vec<_> = locations
            .variables
            .iter()
            .map(|variable| {
                (
                    variable.name.map(|range| &sql[range]),
                    variable
                        .expressions
                        .iter()
                        .map(|expr| expr.statement.as_ref().map(|s| &sql[s.range]))
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            variables,
            [
                // The parameter and `found`.
                (None, vec![]),
                (None, vec![]),
                (Some("ä"), vec![Some("a")]),
                (Some("\"Big\""), vec![Some("'x'")]),
                (Some("k"), vec![]),
                // The row of the cursor's arguments.
                (None, vec![]),
                (Some("c"), vec![Some("select k")]),
                (Some("r"), vec![]),
                (Some("j"), vec![]),
            ]
        );
        assert_eq!(
            statements(sql),
            owned(&[
                ("open c(1);", &["1"]),
                ("for r in c(2) loop", &["2"]),
                ("for j in 1..ä loop", &["1", "ä"]),
                ("-", &[]),
            ])
        );
    }

    #[test]
    fn declarations_have_their_type_as_written() {
        let sql = r#"create function f(a int) returns int language plpgsql as $$
declare
  x int[] := '{}';
  k constant public.mood not null default 'happy';
  u users%rowtype;
  t text collate "C";
  d double precision = 1;
  c cursor for select 1;
  r record;
begin
  for i in 1..a loop null; end loop;
  return 1;
end $$"#;
        let (body, function) = parse(sql);
        let types: Vec<(&str, Option<String>)> = body
            .locate(&function)
            .variables
            .into_iter()
            .filter_map(|variable| Some((&sql[variable.name?], variable.declared_type)))
            .collect();
        let owned = |s: &str| Some(s.to_owned());
        assert_eq!(
            types,
            [
                ("x", owned("int[]")),
                ("k", owned("public.mood")),
                ("u", owned("users%rowtype")),
                ("t", owned("text")),
                ("d", owned("double precision")),
                ("c", None),
                ("r", owned("record")),
                ("i", None),
            ]
        );
    }

    #[test]
    fn locates_parameter_names() {
        let sql = "create function f(a int, out \"B\" text, int, inout /* c */ c int default 1, d variadic int[])
returns record language plpgsql as $$ begin end $$";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).expect("a PL/pgSQL body");
        let names: Vec<_> = body
            .parameter_names()
            .iter()
            .map(|range| range.map(|range| &sql[range]))
            .collect();
        assert_eq!(
            names,
            [Some("a"), Some("\"B\""), None, Some("c"), Some("d")]
        );
    }

    /// The variables that the statements of `sql` name without an expression, by the name of
    /// the datum and the text that names it.
    /// The names of labels and the parts of a name cover the quotes of a quoted name, with its
    /// doubled quotes, like those of an unquoted one.
    #[test]
    fn label_names_and_name_parts_cover_quoted_names() {
        let sql = r#"create function f() returns int language plpgsql as $$
<<"Blk">>
declare
  total int := 0;
begin
  <<"a""b">>
  loop
    exit "a""b";
  end loop "a""b";
  <<scan>>
  loop
    exit scan when "Blk".total > 1;
  end loop scan;
  "Blk".total := 1;
  return total;
end "Blk" $$"#;
        let (body, function) = parse(sql);
        let text = |range: Option<pgls_text_size::TextRange>| range.map(|range| &sql[range]);
        // The function returns a value, so its labelled block isn't wrapped in one of PL/pgSQL.
        let outermost = body.split().outermost_block().expect("the body's block");
        let (declaration, end) = body.label_names(outermost, "Blk");
        assert_eq!(
            (text(declaration), text(end)),
            (Some("\"Blk\""), Some("\"Blk\""))
        );
        let labels: Vec<_> = body
            .locate(&function)
            .statements
            .iter()
            .filter_map(|location| {
                let label = match &location.stmt.node {
                    Some(super::Node::StmtExit(exit)) => exit.label.as_str(),
                    _ => location.stmt.label()?,
                };
                let (declaration, end) = body.label_names(location.piece?, label);
                Some((text(declaration), text(end)))
            })
            .collect();
        assert_eq!(
            labels,
            [
                (Some("\"a\"\"b\""), Some("\"a\"\"b\"")),
                (None, Some("\"a\"\"b\"")),
                (Some("scan"), Some("scan")),
                (None, Some("scan")),
            ]
        );
        let target = sql.find("\"Blk\".total :=").expect("the target");
        let parts = body.name_parts(pgls_text_size::TextRange::at(
            TextSize::try_from(target).unwrap(),
            TextSize::of("\"Blk\".total"),
        ));
        let parts: Vec<_> = parts
            .iter()
            .map(|(name, range)| (name.as_str(), &sql[*range]))
            .collect();
        assert_eq!(parts, [("Blk", "\"Blk\""), ("total", "total")]);
    }

    fn named_variables(sql: &str) -> Vec<(String, &str)> {
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let refname = |dno: usize| match &function.datums[dno].node {
            Some(Datum::Var(var)) => var.refname.clone(),
            Some(Datum::Rec(rec)) => rec.refname.clone(),
            Some(Datum::Recfield(field)) => format!(".{}", field.fieldname),
            other => format!("{other:?}"),
        };
        locations
            .statements
            .iter()
            .flat_map(|location| body.named_variables(location, &function))
            .map(|(dno, range)| (refname(dno), &sql[range]))
            .collect()
    }

    fn named(pairs: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
        pairs
            .iter()
            .map(|(name, text)| (name.to_string(), *text))
            .collect()
    }

    #[test]
    fn names_returned_variables() {
        let sql = "create function f() returns setof int language plpgsql as $$
<<outer>>
declare
  x int := 1;
begin
  if x > 0 then return next x; end if;
  return next /* c */ outer.x;
  return;
end $$";
        assert_eq!(named_variables(sql), named(&[("x", "x"), ("x", "outer.x")]));
    }

    #[test]
    fn names_assignment_targets() {
        let sql = "create function f() returns void language plpgsql as $$
<<blk>>
declare
  x int;
  a int[];
  r record;
begin
  x := 1;
  blk.x = x + 1;
  a[1] := x;
  a[x:x + 1] := array[1, 2];
  r := row(1);
  r.f := 2;
  blk.r.f := 3;
  /* c */ x /* d */ := 4;
end $$";
        assert_eq!(
            named_variables(sql),
            named(&[
                ("x", "x"),
                ("x", "blk.x"),
                ("a", "a"),
                ("a", "a"),
                ("r", "r"),
                ("r", "r"),
                (".f", "f"),
                ("r", "blk.r"),
                (".f", "f"),
                ("x", "x"),
            ])
        );
    }

    #[test]
    fn names_into_targets() {
        let sql = "create function f() returns void language plpgsql as $$
<<blk>>
declare
  x int;
  y text;
  r record;
begin
  select 1 into x;
  select 1, 'a' into strict x, blk.y from t;
  select * into r from t;
  select 1 into r.f;
  insert into t values (1) returning id into x;
  insert into t values (1) returning id, name into strict blk.x, y;
  execute 'select 1' into x;
  execute 'select $1, $2' into strict x, y using 1, (2);
  execute 'select $1' using x into y;
  update t set a = 1 where b = (select 1) returning a into x;
end $$";
        assert_eq!(
            named_variables(sql),
            named(&[
                ("x", "x"),
                ("x", "x"),
                ("y", "blk.y"),
                ("r", "r"),
                ("r", "r"),
                (".f", "f"),
                ("x", "x"),
                ("x", "blk.x"),
                ("y", "y"),
                ("x", "x"),
                ("x", "x"),
                ("y", "y"),
                ("y", "y"),
                ("x", "x"),
            ])
        );
    }

    #[test]
    fn names_fetch_and_diagnostics_targets() {
        let sql = "create function f() returns void language plpgsql as $$
declare
  c cursor for select 1, 2;
  x int;
  y int;
begin
  open c;
  fetch c into x, y;
  fetch next from c into x;
  move c;
  get diagnostics x = row_count;
  get current diagnostics y := pg_routine_oid, x = row_count;
end $$";
        assert_eq!(
            named_variables(sql),
            named(&[
                ("c", "c"),
                ("c", "c"),
                ("x", "x"),
                ("y", "y"),
                ("c", "c"),
                ("x", "x"),
                ("c", "c"),
                ("x", "x"),
                ("y", "y"),
                ("x", "x"),
            ])
        );
    }

    #[test]
    fn names_cursors() {
        let sql = "create function f(rc refcursor) returns void language plpgsql as $$
<<blk>>
declare
  c cursor (p int) for select p;
  x int;
begin
  open c(1);
  open /* c */ blk.c (p := 2);
  open rc scroll for select 1;
  open rc for execute 'select 1';
  fetch c into x;
  fetch from blk.c into x;
  fetch prior in c into x;
  fetch absolute (select 1 from generate_series(1, 2) where 1 in (1)) from c into x;
  fetch relative -1 in c into x;
  move c;
  move forward all in c;
  move backward 2 from rc;
  move last from /* c */ c;
  close c;
  close blk.c;
  for r in c(1) loop end loop;
  <<l>> for r in blk.c (p := 1) loop end loop;
end $$";
        assert_eq!(
            named_variables(sql),
            named(&[
                ("c", "c"),
                ("c", "blk.c"),
                ("p", "p"),
                ("rc", "rc"),
                ("rc", "rc"),
                ("c", "c"),
                ("x", "x"),
                ("c", "blk.c"),
                ("x", "x"),
                ("c", "c"),
                ("x", "x"),
                ("c", "c"),
                ("x", "x"),
                ("c", "c"),
                ("x", "x"),
                ("c", "c"),
                ("c", "c"),
                ("rc", "rc"),
                ("c", "c"),
                ("c", "c"),
                ("c", "blk.c"),
                ("c", "c"),
                ("c", "blk.c"),
                ("p", "p"),
            ])
        );
    }

    #[test]
    fn names_loop_variables() {
        let sql = "create function f() returns void language plpgsql as $$
<<blk>>
declare
  x int;
  y int;
  r record;
  a int[];
begin
  for r in select 1 loop end loop;
  <<inner>> for x, blk.y in select 1, 2 loop end loop;
  for x in execute 'select 1' loop end loop;
  foreach x in array a loop end loop;
  foreach a slice 1 in array a loop end loop;
  -- Declare their variables.
  for i in 1..2 loop end loop;
end $$";
        assert_eq!(
            named_variables(sql),
            named(&[
                ("r", "r"),
                ("x", "x"),
                ("y", "blk.y"),
                ("x", "x"),
                ("x", "x"),
                ("a", "a"),
            ])
        );
    }

    #[test]
    fn variables_without_a_line_have_no_location() {
        // The row of the `OUT` parameters is on line -1, the parameters and `found` on line 0.
        let sql = "create function f(a int, out b int, out c text) language plpgsql as $$
begin
  b := a;
  c := 'x';
end $$";
        let (body, function) = parse(sql);
        let linenos: Vec<i32> = function
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(pgls_query::protobuf::p_lpg_sql_datum::Node::Row(row)) => Some(row.lineno),
                _ => None,
            })
            .collect();
        assert_eq!(linenos, [-1]);
        let locations = body.locate(&function);
        assert!(
            locations
                .variables
                .iter()
                .all(|variable| variable.name.is_none() && variable.expressions.is_empty())
        );
        assert_eq!(
            statements(sql),
            owned(&[
                ("b := a;", &["b := a"]),
                ("c := 'x';", &["c := 'x'"]),
                ("-", &[])
            ])
        );
    }

    #[test]
    fn locates_dynamic_sql_and_queries() {
        let sql = "create function f(t text) returns setof int language plpgsql as $$
declare r record; n int;
begin
  for r in select id from x where id > 0 loop return next r.id; end loop;
  return query select 1;
  return query execute 'select $1' using t;
  execute format('select count(*) from %I', t) into n using t;
  for r in execute 'select 1' loop end loop;
  get diagnostics n = row_count;
  assert n > 0, 'none';
  call p(n);
  commit;
end $$";
        assert_eq!(
            statements(sql),
            owned(&[
                (
                    "for r in select id from x where id > 0 loop",
                    &["select id from x where id > 0"]
                ),
                ("return next r.id;", &["r.id"]),
                ("return query select 1;", &["select 1"]),
                (
                    "return query execute 'select $1' using t;",
                    &["'select $1'", "t"]
                ),
                (
                    "execute format('select count(*) from %I', t) into n using t;",
                    &["format('select count(*) from %I', t)", "t"]
                ),
                ("for r in execute 'select 1' loop", &["'select 1'"]),
                ("get diagnostics n = row_count;", &[]),
                ("assert n > 0, 'none';", &["n > 0", "'none'"]),
                ("call p(n);", &["call p(n)"]),
                ("commit;", &[]),
                ("-", &[]),
            ])
        );
    }

    #[test]
    fn locates_fetch_counts_and_only_declared_variables() {
        let sql = "create function f(c refcursor) returns text language plpgsql as $$
declare x int;
begin
  fetch relative -2 from c into x;
  move backward 2 from c;
  fetch c into x;
  return x;
exception when others then
  return sqlerrm;
end $$";
        assert_eq!(
            statements(sql),
            owned(&[
                ("fetch relative -2 from c into x;", &["-2"]),
                ("move backward 2 from c;", &["2"]),
                ("fetch c into x;", &[]),
                ("return x;", &[]),
                ("return sqlerrm;", &[]),
            ])
        );
        // `sqlstate` and `sqlerrm`, which the exception handler declares, have no declaration,
        // also where their name is on its line.
        let (body, function) = parse(sql);
        let names: Vec<_> = body
            .locate(&function)
            .variables
            .iter()
            .filter_map(|variable| variable.name.map(|range| &sql[range]))
            .collect();
        assert_eq!(names, ["x"]);
    }

    #[test]
    fn places_errors_at_their_token() {
        let error_at = |sql: &str| {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
            let body = PlpgsqlBody::of(&ast, sql).expect("a PL/pgSQL body");
            let error = pgls_query::parse_plpgsql(sql).unwrap_err();
            body.error_range(&error).map(|range| sql[range].to_string())
        };
        for sql in [
            "create function f() returns void language plpgsql as $$\nbegin\n  raise notice 'x' 'y';\nend $$",
            "create function f() returns void language plpgsql as $body$\r\nbegin\r\n  raise notice 'x' 'y';\r\nend $body$",
            "create function f() returns void language plpgsql as 'begin\n  raise notice ''x'' ''y'';\nend'",
        ] {
            let expected = if sql.contains("''y''") {
                "''y''"
            } else {
                "'y'"
            };
            assert_eq!(error_at(sql).as_deref(), Some(expected), "{sql}");
        }
        // The error names line 1. The SQL parser rejects the second `from`.
        let sql = "create function f() returns void language plpgsql as $$\nbegin\n  null; select from from;\nend $$";
        let start = sql.rfind("from").unwrap();
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).unwrap();
        let error = pgls_query::parse_plpgsql(sql).unwrap_err();
        assert_eq!(
            body.error_range(&error).map(std::ops::Range::<usize>::from),
            Some(start..start + 4)
        );
        // In an expression, which PL/pgSQL parses as `SELECT <expression>`: the `*`.
        let sql = "create function f(a int) returns int language plpgsql as $$\nbegin\n  return a + + * 2;\nend $$";
        let start = sql.find("* 2").unwrap();
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).unwrap();
        let error = pgls_query::parse_plpgsql(sql).unwrap_err();
        assert_eq!(
            body.error_range(&error).map(std::ops::Range::<usize>::from),
            Some(start..start + 1),
            "{error}"
        );
        // Neither a token nor one that is in the body.
        for sql in [
            "create function f() returns void language plpgsql as $$\nbegin\n  return 1;\nend $$",
            "create function f() returns void language plpgsql as $$\nbegin\n  null;\n",
        ] {
            if let Ok(ast) = pgls_query::parse(sql) {
                let ast = ast.into_root().unwrap();
                let body = PlpgsqlBody::of(&ast, sql).unwrap();
                let error = pgls_query::parse_plpgsql(sql).unwrap_err();
                assert_eq!(body.error_range(&error), None, "{sql}");
            }
        }
    }

    #[test]
    fn only_plpgsql_bodies_have_one() {
        for sql in [
            "create function f() returns int language sql as $$ select 1 $$",
            "do language plpython3u $$ pass $$",
            "select 1",
        ] {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
            assert!(PlpgsqlBody::of(&ast, sql).is_none(), "{sql}");
        }
        let sql = "do language 'plpgsql' 'begin perform 1; end'";
        assert_eq!(
            statements(sql),
            owned(&[("perform 1;", &["perform 1"]), ("-", &[])])
        );
    }

    /// The statement at the `|` in the body of `create function f(a int)` with the declarations
    /// `declarations` and the statements `body`, which don't compile: its query, its text and the
    /// names in scope in each block, as `name type`. `None` where there is none.
    fn uncompiled(declarations: &str, body: &str) -> Option<(String, String, Vec<String>)> {
        let sql = format!(
            "create function f(a int) returns int language plpgsql as $$\ndeclare\n{declarations}\nbegin\n{body}\nend $$"
        );
        let at = sql.find('|').expect("a cursor");
        let sql = sql.replace('|', "");
        assert!(pgls_query::parse_plpgsql(&sql).is_err(), "{sql}");
        let ast = pgls_query::parse(&sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, &sql).expect("a PL/pgSQL body");
        let found = body.uncompiled_at(TextSize::try_from(at).unwrap())?;
        assert!(found.statement.range.start() <= TextSize::try_from(at).unwrap());
        let blocks = found
            .blocks
            .iter()
            .map(|block| {
                block
                    .iter()
                    .map(|variable| {
                        format!(
                            "{} {}",
                            variable.name,
                            variable.type_name.as_deref().unwrap_or("-")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .collect();
        Some((
            found.statement.sql,
            sql[found.statement.range].to_owned(),
            blocks,
        ))
    }

    fn at(sql: &str, text: &str, blocks: &[&str]) -> Option<(String, String, Vec<String>)> {
        Some((
            sql.to_owned(),
            text.to_owned(),
            blocks.iter().map(|block| block.to_string()).collect(),
        ))
    }

    #[test]
    fn reads_the_statement_at_a_cursor_in_a_body_that_does_not_compile() {
        let declarations = "  total int := 0;\n  name varchar(10);";
        let scope = ["total int, name varchar(10)"];
        // A SQL statement without anything after its `=`, which takes it up to the cursor.
        assert_eq!(
            uncompiled(declarations, "  select * from users where id = |;"),
            at(
                "select * from users where id =",
                "select * from users where id =",
                &scope
            )
        );
        // Without its `;`, it ends before the next PL/pgSQL statement.
        assert_eq!(
            uncompiled(
                declarations,
                "  select * from users where id = |\n  return total;"
            ),
            at(
                "select * from users where id =",
                "select * from users where id =",
                &scope
            )
        );
        // The value of an assignment without its `;`, as a `SELECT`.
        assert_eq!(
            uncompiled(declarations, "  total := to|"),
            at("SELECT to", "to", &scope)
        );
        assert_eq!(
            uncompiled(declarations, "  total := |"),
            at("SELECT ", "", &scope)
        );
        // An `IF`, a `RETURN` or an argument of `RAISE` with nothing typed after it yet.
        for body in [
            "  if | then",
            "  if |; then",
            "  return |;",
            "  raise notice '%', |",
        ] {
            assert_eq!(
                uncompiled(declarations, body),
                at("SELECT ", "", &scope),
                "{body}"
            );
        }
        // The condition of an `IF` without its `THEN`, and a statement in one without `END IF`.
        assert_eq!(
            uncompiled(declarations, "  if total > |"),
            at("SELECT total >", "total >", &scope)
        );
        assert_eq!(
            uncompiled(
                declarations,
                "  if total > 0 then\n    perform 1 from users where |"
            ),
            at("SELECT 1 from users where", "1 from users where", &scope)
        );
        // The condition of `EXIT WHEN`, and the query of a `FOR` loop and of `RETURN QUERY`.
        assert_eq!(
            uncompiled(declarations, "  loop exit when total > |"),
            at("SELECT total >", "total >", &scope)
        );
        assert_eq!(
            uncompiled(
                declarations,
                "  for r in select | from users loop\n  end loop;"
            ),
            at("select  from users", "select  from users", &scope)
        );
        assert_eq!(
            uncompiled(declarations, "  return query select |"),
            at("select", "select", &scope)
        );
        // A SQL `CASE` doesn't end the statement at its `THEN`, `ELSE` or `END`.
        assert_eq!(
            uncompiled(
                declarations,
                "  total := case when a > 0 then 1 else 0 end + |\n  perform 1;"
            ),
            at(
                "SELECT case when a > 0 then 1 else 0 end +",
                "case when a > 0 then 1 else 0 end +",
                &scope
            )
        );
        // `;` and keywords in strings and comments don't end it.
        assert_eq!(
            uncompiled(
                declarations,
                "  select 'a; then' /* ; begin */ -- end;\n    from users where |"
            ),
            at(
                "select 'a; then' /* ; begin */ -- end;\n    from users where",
                "select 'a; then' /* ; begin */ -- end;\n    from users where",
                &scope
            )
        );
    }

    #[test]
    fn reads_the_declarations_in_scope_in_a_body_that_does_not_compile() {
        // The default of a declaration sees the declarations before it.
        assert_eq!(
            uncompiled("  total int := 0;\n  other int := tot|", "  return 1;"),
            at("SELECT tot", "tot", &["total int"])
        );
        // A declaration without a default yet has no SQL, and aliases aren't variables.
        assert_eq!(
            uncompiled("  total int := 0;\n  other int|", "  return 1;"),
            None
        );
        assert_eq!(
            uncompiled(
                "  b alias for a;\n  c constant public.mood not null := 'x';\n  cur cursor for select 1;",
                "  return |"
            ),
            at("SELECT ", "", &["c public.mood, cur -"])
        );
        // Nested blocks, which end at their `END` but not at `END IF` or `END LOOP`.
        let declarations = "  outer_v int;";
        assert_eq!(
            uncompiled(
                declarations,
                "  declare inner_v text; begin\n    if true then null; end if;\n    loop null; end loop;\n    outer_v := |\n  end;"
            ),
            at("SELECT ", "", &["outer_v int", "inner_v text"])
        );
        assert_eq!(
            uncompiled(
                declarations,
                "  declare inner_v text; begin null; end;\n  begin\n    outer_v := |\n  end;"
            ),
            at("SELECT ", "", &["outer_v int", ""])
        );
        // The variable of an integer `FOR` loop, in its body but not in its bounds.
        assert_eq!(
            uncompiled(declarations, "  for i in 1..10 loop\n    outer_v := |"),
            at("SELECT ", "", &["outer_v int", "i integer"])
        );
        assert_eq!(
            uncompiled(declarations, "  for i in 1..|"),
            at("SELECT ", "", &["outer_v int"])
        );
        // An assignment without its `;` before the next one.
        assert_eq!(
            uncompiled(declarations, "  outer_v := 1\n  outer_v := outer_|"),
            at("SELECT outer_", "outer_", &["outer_v int"])
        );
    }

    /// Postgres skips a vertical tab around the body like any other whitespace.
    #[test]
    fn the_content_is_without_postgres_whitespace() {
        let sql = "do $$\x0b begin end \x0b$$";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).expect("a PL/pgSQL body");
        assert_eq!(&sql[body.content_range().unwrap()], "begin end");
    }

    #[test]
    fn reads_nothing_between_statements_or_in_comments_and_keywords() {
        let declarations = "  total int;";
        for body in [
            "  total := 1;\n  |\n  total := 2",
            "  if total > 0 th|en",
            "  -- total := |\n  total := 1",
            "  if total > 0 then |",
        ] {
            assert_eq!(uncompiled(declarations, body), None, "{body}");
        }
    }
}
