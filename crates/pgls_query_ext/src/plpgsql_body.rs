//! The body of a PL/pgSQL function or `DO` block, and where the statements, expressions and
//! variables of its parse tree ([`pgls_query::parse_plpgsql`]) are in the statement that holds it.
//!
//! The tree has no offsets: statements and variables have the line they start on, counted from
//! the line of the opening quote of the body at `\n` only ([`plpgsql_location_to_lineno`]), and
//! expressions keep their SQL as text, copied from the body. [`PlpgsqlBody::locate`] finds each
//! expression after the one before it, from the line of its statement, among the tokens of the
//! body, which PL/pgSQL scans with Postgres' scanner too. The text of an expression is the text of
//! the body, except that PL/pgSQL
//!
//! - replaces the `INTO target` of a SQL statement with as many spaces ([`make_execsql_stmt`]),
//! - writes `SELECT` for the `PERFORM` of a `PERFORM` statement ([`stmt_perform`]),
//! - writes the `WHEN` values of a `CASE` with a test expression as `"__Case__Variable_N__" IN
//!   (values)` ([`make_case`]),
//! - and builds the query of the arguments of a cursor from their texts ([`read_cursor_args`]).
//!
//! The first three are mapped by the [`OffsetMap`] of the expression; the arguments of a cursor
//! aren't located.
//!
//! [`plpgsql_location_to_lineno`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_scanner.c#L551
//! [`make_execsql_stmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3042
//! [`stmt_perform`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1976
//! [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4122
//! [`read_cursor_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3833

use pgls_query::Identifier;
use pgls_query::NodeEnum;
use pgls_query::protobuf::{
    CreateFunctionStmt, PLpgSqlDatum, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, Token,
    p_lpg_sql_datum, p_lpg_sql_stmt::Node,
};
use pgls_text_size::{TextRange, TextSize};

use crate::function_body::{
    EmbeddedKind, EmbeddedStatement, Escape, Language, OffsetMap, StringBody, string_body, tokens,
};

/// How many steps [`PlpgsqlBody::locate`] takes: about four per statement and one per
/// expression. Postgres stores the number of a statement in 32 bits, and a body of millions of
/// statements takes it minutes to compile, so a walk that gets this far is broken.
const WALK_STEPS_MAX: usize = 10_000_000;

/// The start of the name of the variable that PL/pgSQL compares the `WHEN` values of a `CASE`
/// with a test expression to, see [`make_case`].
///
/// [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4122
const CASE_VARIABLE_PREFIX: &str = "\"__Case__Variable_";

/// The body of a PL/pgSQL function or `DO` block in the text of the statement that holds it.
#[derive(Debug, Clone)]
pub struct PlpgsqlBody<'a> {
    /// The text of the statement.
    sql: &'a str,
    /// The value of the string constant, which PL/pgSQL compiles.
    value: String,
    /// Where the string constant's text is in the statement.
    range: TextRange,
    /// Maps offsets in `value` to the constant's text, which differ where it escapes characters.
    offsets: OffsetMap,
    /// The tokens of `value`, comments included.
    tokens: Vec<BodyToken>,
    /// The offset in `value` of the start of each line, line 1 first. PL/pgSQL counts lines at
    /// `\n` only, unlike [`pgls_line_index`], which also breaks them at a lone `\r`.
    line_starts: Vec<TextSize>,
}

#[derive(Debug, Clone, Copy)]
struct BodyToken {
    kind: Token,
    range: TextRange,
}

/// Where the statements, expressions and variables of a PL/pgSQL function are in the statement
/// that creates it, see [`PlpgsqlBody::locate`].
#[derive(Debug, Clone)]
pub struct PlpgsqlLocations<'f> {
    /// The statements of [`PLpgSqlFunction::statements`], in its order.
    pub statements: Vec<StatementLocation<'f>>,
    /// The variables of [`PLpgSqlFunction::datums`], in its order.
    pub variables: Vec<VariableLocation<'f>>,
}

impl<'f> PlpgsqlLocations<'f> {
    /// The statements and expressions that were found, of the statements and of the variables'
    /// defaults, in source order, each with its expression.
    pub fn into_embedded(self) -> Vec<(&'f PLpgSqlExpr, EmbeddedStatement)> {
        let statements = self
            .statements
            .into_iter()
            .flat_map(|stmt| stmt.expressions);
        let variables = self
            .variables
            .into_iter()
            .flat_map(|variable| variable.expressions);
        let mut embedded: Vec<_> = statements
            .chain(variables)
            .filter_map(|expression| Some((expression.expr, expression.statement?)))
            .collect();
        embedded.sort_by_key(|(_, stmt)| (stmt.range.start(), stmt.range.end()));
        embedded
    }
}

#[derive(Debug, Clone)]
pub struct StatementLocation<'f> {
    pub stmt: &'f PLpgSqlStmt,
    /// A statement up to its `;`, or the head of one with a body: an `IF` up to its `THEN`, a
    /// loop up to its `LOOP`, a `CASE` up to its test expression and a block's `BEGIN`. `None`
    /// for a statement that PL/pgSQL adds and where its first token isn't on its line.
    pub range: Option<TextRange>,
    /// The expressions of [`PLpgSqlStmt::expressions`], in source order.
    pub expressions: Vec<ExpressionLocation<'f>>,
}

#[derive(Debug, Clone)]
pub struct ExpressionLocation<'f> {
    pub expr: &'f PLpgSqlExpr,
    /// The expression's query, where it is in the statement and how their offsets map. `None`
    /// where it wasn't found, like the arguments of a cursor, which PL/pgSQL rewrites.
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
    /// The expressions of [`PLpgSqlDatum::expressions`].
    pub expressions: Vec<ExpressionLocation<'f>>,
}

/// An expression found in the body.
struct Found {
    /// Where the expression is in the body's value.
    range: TextRange,
    /// The parts of the query that differ from the body, see [`OffsetMap::slice_replaced`].
    replaced: Vec<Escape>,
}

/// How the head of a statement ends, see [`StatementLocation::range`].
#[derive(Debug, Clone, Copy)]
enum HeadEnd {
    /// At the `;` that ends the statement.
    Semicolon,
    /// At the keyword, like the `THEN` of an `IF`.
    Keyword(&'static str),
    /// After its start or its expressions.
    Located,
}

/// A step of [`PlpgsqlBody::locate`], in source order.
enum Step<'f> {
    Statement(&'f PLpgSqlStmt),
    /// The first token of the statement at `index`: one of `keywords`, on its line.
    Start {
        index: usize,
        keywords: &'static [&'static str],
    },
    /// Moves past a keyword, like the `IN` of a `FOR` loop, which its variable comes before.
    Skip(&'static str),
    /// An expression of the statement at `index`, on line `lineno` or after it.
    Expression {
        index: usize,
        expr: &'f PLpgSqlExpr,
        lineno: i32,
    },
    /// An expression that PL/pgSQL builds instead of copying it from the body.
    Rewritten {
        index: usize,
        expr: &'f PLpgSqlExpr,
    },
    End {
        index: usize,
        end: HeadEnd,
    },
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

impl<'a> PlpgsqlBody<'a> {
    /// The body of the PL/pgSQL function that `stmt` creates, or of the PL/pgSQL `DO` block
    /// `stmt` is. `sql` is the text of `stmt`. `None` for other statements, and if the body can't
    /// be found in `sql` or scanned, like a string with an invalid escape.
    pub fn of(stmt: &NodeEnum, sql: &'a str) -> Option<Self> {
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
        let tokens = pgls_query::scan(&value)
            .ok()?
            .tokens
            .iter()
            .map(|token| {
                Some(BodyToken {
                    kind: token.token(),
                    range: token.range()?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let line_starts = std::iter::once(Some(TextSize::from(0)))
            .chain(value.match_indices('\n').map(|(i, _)| size(i + 1)))
            .collect::<Option<Vec<_>>>()?;
        debug_assert!(
            usize::from(range.end()) <= sql.len(),
            "the body is in the statement"
        );
        Some(Self {
            sql,
            value,
            range,
            offsets,
            tokens,
            line_starts,
        })
    }

    /// The value of the body, which PL/pgSQL compiles and whose offsets [`Self::to_statement`]
    /// maps.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// The range in the statement of `range` in the body's value.
    pub fn to_statement(&self, range: TextRange) -> TextRange {
        let range = self.offsets.range_to_source(range) + self.range.start();
        debug_assert!(
            self.range.contains_range(range)
                && self.sql.is_char_boundary(range.start().into())
                && self.sql.is_char_boundary(range.end().into()),
            "{range:?} is in the body {:?} and on character boundaries",
            self.range
        );
        range
    }

    /// The range in the statement of the token at `offset` of the statement. `None` if `offset`
    /// isn't in a token of the body, like at its end.
    pub fn token_at(&self, offset: TextSize) -> Option<TextRange> {
        let offset = self
            .offsets
            .to_statement(offset.checked_sub(self.range.start())?);
        let index = self
            .tokens
            .partition_point(|token| token.range.end() <= offset);
        let token = self.tokens.get(index)?;
        token
            .range
            .contains(offset)
            .then(|| self.to_statement(token.range))
    }

    /// The expression whose query is `query`, on line `lineno` or after it, see [`Self::find`].
    /// `None` if there is none, or the line is not in the body. Its kind is
    /// [`EmbeddedKind::PlpgsqlExpression`]: a query alone doesn't tell whether it is a statement.
    pub fn find_expression(&self, query: &str, lineno: i32) -> Option<EmbeddedStatement> {
        let line = self.line(lineno)?;
        let found = self.find(query, line.start(), line.end())?;
        Some(self.embedded(query, found, EmbeddedKind::PlpgsqlExpression))
    }

    /// Where in the statement libpg_query's PL/pgSQL parser rejects the body, see
    /// [`pgls_query::Error::Plpgsql`]: the first token from the start of the line of the error
    /// on whose text its message says it is at or near. The line can be one before the statement
    /// that fails, so the token can be an earlier one with the same text. `None`
    /// for an error without a line or a token, like `RETURN cannot have a parameter in function
    /// returning void`, and if the token isn't in the body, like the `SELECT` that PL/pgSQL
    /// writes for a `PERFORM`.
    ///
    /// Takes O(body).
    pub fn error_range(&self, error: &pgls_query::Error) -> Option<TextRange> {
        let pgls_query::Error::Plpgsql {
            lineno: Some(lineno),
            ..
        } = error
        else {
            return None;
        };
        let near = error.near()?;
        let line = self.line(*lineno)?;
        let token = (self.token_index(line.start())..self.tokens.len())
            .find(|&i| self.text(i) == near)
            .and_then(|i| self.tokens.get(i))?;
        Some(self.to_statement(token.range))
    }

    /// The statement that plpgsql_check names `name` on line `lineno`, like `RETURN QUERY` or
    /// `IF`: from its words, or the first token of the line if it is a name like `assignment`.
    /// An `IF` or `ELSIF` goes up to its `THEN`, any other statement up to its `;` or the end of
    /// the line.
    pub fn statement_at(&self, lineno: i32, name: &str) -> Option<TextRange> {
        let line = self.line(lineno)?;
        let first = self.token_index(line.start());
        let last = self.token_index(line.end());
        let words: Vec<&str> = name.split_whitespace().collect();
        let start = (first..last)
            .find(|&i| {
                words.iter().enumerate().all(|(j, word)| {
                    self.is_word(i + j)
                        && i + j < last
                        && self.text(i + j).eq_ignore_ascii_case(word)
                })
            })
            .or_else(|| (first..last).find(|&i| !self.is_comment(i)))?;
        let end = if name.eq_ignore_ascii_case("if") || name.eq_ignore_ascii_case("elsif") {
            (start..self.tokens.len()).find(|&i| self.is_keyword(i, "then"))?
        } else {
            (start..last)
                .find(|&i| self.tokens.get(i).is_some_and(|t| t.kind == Token::Ascii59))
                .or_else(|| (start..last).rev().find(|&i| !self.is_comment(i)))?
        };
        Some(self.to_statement(TextRange::new(
            self.tokens.get(start)?.range.start(),
            self.tokens.get(end)?.range.end(),
        )))
    }

    /// Where each parameter of `create_fn`, the statement of this body, is declared by its name
    /// in the statement, in the order of [`CreateFunctionStmt::parameters`], which is the order
    /// of the first datums of the function ([`plpgsql_compile_callback`]). `None` for a
    /// parameter without a name. A parameter's location is that of its first token, its mode or
    /// its name, so the name is one of its first two tokens.
    ///
    /// Takes O(statement): it scans the statement again.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
    pub fn parameter_names(&self, create_fn: &CreateFunctionStmt) -> Vec<Option<TextRange>> {
        let tokens = tokens(self.sql).unwrap_or_default();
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
                    .filter_map(|token| Some((token.range()?, token.text(self.sql)?)))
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
    /// - and the variables of a loop over a query or an array ([`for_control`],
    ///   [`stmt_foreach_a`]). An integer loop and a loop over a cursor declare theirs.
    ///
    /// A field of a record, like `r.f := ...`, names its record `r`. `location` is where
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
    pub fn named_variables(
        &self,
        location: &StatementLocation<'_>,
        function: &PLpgSqlFunction,
    ) -> Vec<(usize, TextRange)> {
        let Some(range) = location.range else {
            return Vec::new();
        };
        let value = |offset: TextSize| {
            offset
                .checked_sub(self.range.start())
                .map(|offset| self.offsets.to_statement(offset))
        };
        let (Some(start), Some(end)) = (value(range.start()), value(range.end())) else {
            return Vec::new();
        };
        // The tokens of the statement, its `;` included.
        let (first, end) = (self.token_index(start), self.token_index(end));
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
                            self.tokens.get(i).map(|token| token.kind),
                            Some(Token::ColonEquals | Token::Ascii61 | Token::Ascii91)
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
            Some(Node::StmtFetch(stmt)) if !stmt.is_move => list(
                self.target_names(self.top_level_into(first, end), end),
                stmt.target_dno,
            ),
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
            _ => None,
        };
        named
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(words, dno)| {
                // A field of a record is a datum of its own, named by its record and its name.
                let (dno, words) = match &function.datums.get(dno)?.node {
                    Some(p_lpg_sql_datum::Node::Recfield(field)) => {
                        (usize_of(field.recparentno)?, words.split_last()?.1)
                    }
                    _ => (dno, words.as_slice()),
                };
                let start = self.tokens.get(*words.first()?)?.range.start();
                let end = self.tokens.get(*words.last()?)?.range.end();
                Some((dno, self.to_statement(TextRange::new(start, end))))
            })
            .collect()
    }

    /// The words of the variable that the `RETURN` statement at `first` returns, after its
    /// `keywords` first tokens and before its `;`.
    fn returned_name(&self, first: usize, end: usize, keywords: usize) -> Option<Vec<usize>> {
        let start = (first..end)
            .filter(|&i| !self.is_comment(i))
            .nth(keywords)?;
        let (words, after) = self.name_at(start, end)?;
        let semicolon = self.skip_comments(after, end)?;
        (self.tokens.get(semicolon)?.kind == Token::Ascii59).then_some(words)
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
            self.tokens.get(i).is_some_and(|token| {
                token.kind == Token::Into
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
            match self.tokens.get(i).map(|token| token.kind) {
                Some(Token::Ascii40 | Token::Ascii91) => depth += 1,
                Some(Token::Ascii41 | Token::Ascii93) => depth = depth.saturating_sub(1),
                Some(Token::Into) => return depth == 0,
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
                self.tokens.get(assign)?.kind,
                Token::ColonEquals | Token::Ascii61
            ) {
                return None;
            }
            let item = self.skip_comments(assign + 1, end)?;
            let next = self.skip_comments(item + 1, end)?;
            match self.tokens.get(next)?.kind {
                Token::Ascii44 => i = next + 1,
                Token::Ascii59 => return Some(names),
                _ => return None,
            }
        }
    }

    /// Where the statements, expressions and variables of `function`, the parse tree of this
    /// body, are in the statement. Each expression is searched for after the one before it, from
    /// the line of its statement, so that the same text twice on a line is told apart.
    ///
    /// Takes O(body): the body was scanned once by [`Self::of`], each query is scanned, and the
    /// cursor only moves forward. A search that fails, like for a statement that PL/pgSQL
    /// rewrote, scans the rest of its line and its statement again.
    pub fn locate<'f>(&self, function: &'f PLpgSqlFunction) -> PlpgsqlLocations<'f> {
        let mut statements = Vec::new();
        // The start of each statement in `statements`, in the body's value.
        let mut starts: Vec<Option<TextSize>> = Vec::new();
        // Where the search for the next statement or expression starts, in the body's value.
        let mut cursor = TextSize::from(0);
        let mut stack: Vec<Step<'f>> = Vec::new();
        if let Some(action) = &function.action {
            let handlers = action.exceptions.iter().flat_map(|block| &block.exc_list);
            stack.extend(
                handlers
                    .flat_map(|handler| &handler.action)
                    .rev()
                    .map(Step::Statement),
            );
            stack.extend(action.body.iter().rev().map(Step::Statement));
        }
        let mut steps = 0;
        while let Some(step) = stack.pop() {
            steps += 1;
            if steps > WALK_STEPS_MAX {
                tracing::warn!(
                    "stopped locating the statements of a PL/pgSQL body after {WALK_STEPS_MAX} steps"
                );
                break;
            }
            match step {
                Step::Statement(stmt) => {
                    let index = statements.len();
                    statements.push(StatementLocation {
                        stmt,
                        range: None,
                        expressions: Vec::new(),
                    });
                    starts.push(None);
                    stack.extend(Self::steps(stmt, index).into_iter().rev());
                }
                Step::Start { index, keywords } => {
                    let Some(lineno) = statements.get(index).map(|s| s.stmt.lineno()) else {
                        continue;
                    };
                    let Some(line) = self.line(lineno) else {
                        continue;
                    };
                    let first = self.token_index(line.start().max(cursor));
                    let last = self.token_index(line.end());
                    let keyword = (first..last)
                        .find(|&i| keywords.iter().any(|keyword| self.is_keyword(i, keyword)));
                    if let Some(token) = keyword.and_then(|i| self.tokens.get(i)) {
                        if let Some(start) = starts.get_mut(index) {
                            *start = Some(token.range.start());
                        }
                        cursor = token.range.end();
                    }
                }
                Step::Skip(keyword) => {
                    let first = self.token_index(cursor);
                    let found = (first..self.window_end(first))
                        .find(|&i| self.is_keyword(i, keyword))
                        .and_then(|i| self.tokens.get(i));
                    if let Some(token) = found {
                        cursor = token.range.end();
                    }
                }
                Step::Expression {
                    index,
                    expr,
                    lineno,
                } => {
                    let found = self.line(lineno).and_then(|line| {
                        self.find(&expr.query, line.start().max(cursor), line.end())
                    });
                    let statement = found.map(|found| {
                        cursor = found.range.end();
                        if let Some(start @ None) = starts.get_mut(index) {
                            *start = Some(found.range.start());
                        }
                        self.expression(expr, found)
                    });
                    if let Some(location) = statements.get_mut(index) {
                        location
                            .expressions
                            .push(ExpressionLocation { expr, statement });
                    }
                }
                Step::Rewritten { index, expr } => {
                    if let Some(location) = statements.get_mut(index) {
                        location.expressions.push(ExpressionLocation {
                            expr,
                            statement: None,
                        });
                    }
                }
                Step::End { index, end } => {
                    let Some(Some(start)) = starts.get(index).copied() else {
                        continue;
                    };
                    let from = self.token_index(cursor.max(start));
                    let token = match end {
                        HeadEnd::Semicolon => (from..self.tokens.len()).find(|&i| {
                            self.tokens.get(i).is_some_and(|t| t.kind == Token::Ascii59)
                        }),
                        HeadEnd::Keyword(keyword) => {
                            (from..self.window_end(from)).find(|&i| self.is_keyword(i, keyword))
                        }
                        HeadEnd::Located => None,
                    };
                    let end = token
                        .and_then(|i| self.tokens.get(i))
                        .map_or(cursor.max(start), |token| token.range.end());
                    cursor = end;
                    if let Some(location) = statements.get_mut(index) {
                        location.range = Some(self.to_statement(TextRange::new(start, end)));
                    }
                }
            }
        }
        PlpgsqlLocations {
            statements,
            variables: function
                .datums
                .iter()
                .map(|datum| self.variable(datum))
                .collect(),
        }
    }

    /// The steps that locate `stmt`, the statement at `index`: its start, its expressions in
    /// source order, the end of its head, and the statements and expressions of its body.
    fn steps<'f>(stmt: &'f PLpgSqlStmt, index: usize) -> Vec<Step<'f>> {
        let lineno = stmt.lineno();
        let start = |keywords: &'static [&'static str]| Step::Start { index, keywords };
        let expression = |expr: &'f PLpgSqlExpr| Step::Expression {
            index,
            expr,
            lineno,
        };
        let expressions = |exprs: &[&'f Option<PLpgSqlExpr>]| {
            exprs
                .iter()
                .filter_map(|expr| expr.as_ref())
                .map(expression)
                .collect::<Vec<_>>()
        };
        let list = |exprs: &'f [PLpgSqlExpr]| exprs.iter().map(expression).collect::<Vec<_>>();
        let end = |end| Step::End { index, end };
        let statements = |stmts: &'f [PLpgSqlStmt]| stmts.iter().map(Step::Statement);
        let Some(node) = &stmt.node else {
            return Vec::new();
        };
        let mut steps = Vec::new();
        match node {
            Node::StmtBlock(block) => {
                steps.extend([start(&["begin"]), end(HeadEnd::Located)]);
                steps.extend(statements(&block.body));
                let handlers = block.exceptions.iter().flat_map(|block| &block.exc_list);
                steps.extend(handlers.flat_map(|handler| statements(&handler.action)));
            }
            Node::StmtAssign(stmt) => {
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtIf(stmt) => {
                steps.push(start(&["if"]));
                steps.extend(expressions(&[&stmt.cond]));
                steps.push(end(HeadEnd::Keyword("then")));
                steps.extend(statements(&stmt.then_body));
                for elsif in &stmt.elsif_list {
                    if let Some(cond) = &elsif.cond {
                        steps.push(Step::Expression {
                            index,
                            expr: cond,
                            lineno: elsif.lineno,
                        });
                    }
                    steps.extend(statements(&elsif.stmts));
                }
                steps.extend(statements(&stmt.else_body));
            }
            Node::StmtCase(stmt) => {
                steps.push(start(&["case"]));
                steps.extend(expressions(&[&stmt.t_expr]));
                steps.push(end(HeadEnd::Located));
                for when in &stmt.case_when_list {
                    if let Some(expr) = &when.expr {
                        steps.push(Step::Expression {
                            index,
                            expr,
                            lineno: when.lineno,
                        });
                    }
                    steps.extend(statements(&when.stmts));
                }
                steps.extend(statements(&stmt.else_stmts));
            }
            Node::StmtLoop(stmt) => {
                steps.extend([start(&["loop"]), end(HeadEnd::Located)]);
                steps.extend(statements(&stmt.body));
            }
            Node::StmtWhile(stmt) => {
                steps.push(start(&["while"]));
                steps.extend(expressions(&[&stmt.cond]));
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtFori(stmt) => {
                steps.extend([start(&["for"]), Step::Skip("in")]);
                steps.extend(expressions(&[&stmt.lower, &stmt.upper, &stmt.step]));
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtFors(stmt) => {
                steps.extend([start(&["for"]), Step::Skip("in")]);
                steps.extend(expressions(&[&stmt.query]));
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtForc(stmt) => {
                steps.push(start(&["for"]));
                if let Some(expr) = &stmt.argquery {
                    steps.push(Step::Rewritten { index, expr });
                }
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtForeachA(stmt) => {
                steps.extend([start(&["foreach"]), Step::Skip("array")]);
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtDynfors(stmt) => {
                steps.extend([start(&["for"]), Step::Skip("in")]);
                steps.extend(expressions(&[&stmt.query]));
                steps.extend(list(&stmt.params));
                steps.push(end(HeadEnd::Keyword("loop")));
                steps.extend(statements(&stmt.body));
            }
            Node::StmtExit(stmt) => {
                steps.push(start(&["exit", "continue"]));
                steps.extend(expressions(&[&stmt.cond]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtReturn(stmt) => {
                steps.push(start(&["return"]));
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtReturnNext(stmt) => {
                steps.push(start(&["return"]));
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtReturnQuery(stmt) => {
                steps.push(start(&["return"]));
                steps.extend(expressions(&[&stmt.query, &stmt.dynquery]));
                steps.extend(list(&stmt.params));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtRaise(stmt) => {
                steps.push(start(&["raise"]));
                steps.extend(list(&stmt.params));
                let options: Vec<_> = stmt.options.iter().map(|option| &option.expr).collect();
                steps.extend(expressions(&options));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtAssert(stmt) => {
                steps.push(start(&["assert"]));
                steps.extend(expressions(&[&stmt.cond, &stmt.message]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtExecsql(stmt) => {
                steps.extend(expressions(&[&stmt.sqlstmt]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtDynexecute(stmt) => {
                steps.push(start(&["execute"]));
                steps.extend(expressions(&[&stmt.query]));
                steps.extend(list(&stmt.params));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtOpen(stmt) => {
                steps.push(start(&["open"]));
                if let Some(expr) = &stmt.argquery {
                    steps.push(Step::Rewritten { index, expr });
                }
                steps.extend(expressions(&[&stmt.query, &stmt.dynquery]));
                steps.extend(list(&stmt.params));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtFetch(stmt) => {
                steps.push(start(&["fetch", "move"]));
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtPerform(stmt) => {
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtCall(stmt) => {
                steps.extend(expressions(&[&stmt.expr]));
                steps.push(end(HeadEnd::Semicolon));
            }
            Node::StmtGetdiag(_) => steps.extend([start(&["get"]), end(HeadEnd::Semicolon)]),
            Node::StmtClose(_) => steps.extend([start(&["close"]), end(HeadEnd::Semicolon)]),
            Node::StmtCommit(_) => steps.extend([start(&["commit"]), end(HeadEnd::Semicolon)]),
            Node::StmtRollback(_) => {
                steps.extend([start(&["rollback"]), end(HeadEnd::Semicolon)]);
            }
        }
        steps
    }

    /// Where `datum` is declared, by its name on its line, and its expressions after the name.
    fn variable<'f>(&self, datum: &'f PLpgSqlDatum) -> VariableLocation<'f> {
        let refname = match &datum.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => var.refname.as_str(),
            Some(p_lpg_sql_datum::Node::Row(row)) => row.refname.as_str(),
            Some(p_lpg_sql_datum::Node::Rec(rec)) => rec.refname.as_str(),
            Some(p_lpg_sql_datum::Node::Recfield(_)) | None => "",
        };
        let line = datum.lineno().and_then(|lineno| self.line(lineno));
        let name_index = line.and_then(|line| {
            let first = self.token_index(line.start());
            let last = self.token_index(line.end());
            (first..last)
                .find(|&i| self.is_word(i) && Identifier::new(self.text(i)).name() == refname)
        });
        let name = name_index
            .and_then(|i| self.tokens.get(i))
            .map(|token| token.range);
        let expressions = datum
            .expressions()
            .into_iter()
            .map(|expr| ExpressionLocation {
                expr,
                statement: name
                    .zip(line)
                    .and_then(|(name, line)| self.find(&expr.query, name.end(), line.end()))
                    .map(|found| self.expression(expr, found)),
            })
            .collect();
        VariableLocation {
            datum,
            name: name.map(|name| self.to_statement(name)),
            declared_type: name_index.and_then(|i| self.declared_type(i)),
            expressions,
        }
    }

    /// The type of the declaration whose name is the token at `index`, as written: the tokens
    /// after the name and `CONSTANT`, up to its `COLLATE`, `NOT NULL`, default or `;`
    /// ([`decl_statement`]). `None` for cursors and aliases, and the variables of `FOR` loops.
    ///
    /// [`decl_statement`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L523
    fn declared_type(&self, index: usize) -> Option<String> {
        let mut first = index + 1;
        if self.is_keyword(first, "constant") {
            first += 1;
        }
        if ["alias", "cursor", "no", "scroll", "in"]
            .iter()
            .any(|keyword| self.is_keyword(first, keyword))
        {
            return None;
        }
        let end = (first..self.window_end(first)).find(|&i| {
            self.tokens
                .get(i)
                .is_some_and(|token| matches!(token.kind, Token::ColonEquals | Token::Ascii61))
                || ["collate", "not", "default"]
                    .iter()
                    .any(|keyword| self.is_keyword(i, keyword))
        });
        let end = end.unwrap_or_else(|| self.window_end(first));
        if end <= first {
            return None;
        }
        let range = TextRange::new(
            self.tokens.get(first)?.range.start(),
            self.tokens.get(end - 1)?.range.end(),
        );
        self.value
            .get(std::ops::Range::<usize>::from(range))
            .map(str::to_owned)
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

    /// The index of the first token that starts at `offset` of the value or after it.
    fn token_index(&self, offset: TextSize) -> usize {
        self.tokens
            .partition_point(|token| token.range.start() < offset)
    }

    /// The index of the first `;` from the token at `index` on, where a statement ends.
    fn window_end(&self, index: usize) -> usize {
        self.tokens
            .get(index..)
            .and_then(|tokens| tokens.iter().position(|token| token.kind == Token::Ascii59))
            .map_or(self.tokens.len(), |position| index + position)
    }

    fn text(&self, index: usize) -> &str {
        self.tokens
            .get(index)
            .and_then(|token| self.value.get(std::ops::Range::<usize>::from(token.range)))
            .unwrap_or_default()
    }

    fn is_comment(&self, index: usize) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| matches!(token.kind, Token::SqlComment | Token::CComment))
    }

    /// Whether the token at `index` is a word, a keyword or an identifier, and not a constant,
    /// an operator or a comment.
    fn is_word(&self, index: usize) -> bool {
        self.text(index)
            .starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '"')
            && self.tokens.get(index).is_some_and(|token| {
                !matches!(
                    token.kind,
                    Token::SqlComment | Token::CComment | Token::Sconst | Token::Usconst
                )
            })
    }

    fn is_keyword(&self, index: usize, keyword: &str) -> bool {
        self.is_word(index) && self.text(index).eq_ignore_ascii_case(keyword)
    }

    /// The expression whose query is `query` at `from` of the body's value or after it. It starts
    /// before `line_end`, the end of the line of its statement, or before the next `;`, and
    /// doesn't contain a `;`: PL/pgSQL reads expressions up to a `;` outside of string constants,
    /// like the scanner splits them. So a search takes O(line + statement).
    fn find(&self, query: &str, from: TextSize, line_end: TextSize) -> Option<Found> {
        // The `WHEN` values of a `CASE` with a test expression are compared to a variable.
        let (prefix, inner, suffix) = match query
            .strip_prefix(CASE_VARIABLE_PREFIX)
            .and_then(|rest| rest.split_once("\" IN ("))
            .and_then(|(_, values)| values.strip_suffix(')'))
        {
            Some(values) => (query.len() - values.len() - 1, values, 1),
            None => (0, query, 0),
        };
        let query_tokens: Vec<TextRange> = pgls_query::scan(inner)
            .ok()?
            .tokens
            .iter()
            .map(|token| token.range())
            .collect::<Option<_>>()?;
        let first = self.token_index(from);
        let mut end = self.window_end(first);
        let last = end.max(self.token_index(line_end));
        let mut found = None;
        for i in first..last {
            if i == end {
                end = self.window_end(i + 1);
                continue;
            }
            found = self.match_at(i, end, inner, &query_tokens);
            if found.is_some() {
                break;
            }
        }
        let mut found = found?;
        if prefix > 0 {
            let size = |offset: usize| TextSize::try_from(offset).unwrap_or_default();
            let len = found.range.len();
            let at = |offset: TextSize| TextRange::empty(offset);
            for part in &mut found.replaced {
                part.statement += size(prefix);
            }
            found.replaced.insert(
                0,
                Escape {
                    statement: TextRange::up_to(size(prefix)),
                    source: at(0.into()),
                },
            );
            found.replaced.push(Escape {
                statement: TextRange::at(size(prefix) + size(inner.len()), size(suffix)),
                source: at(len),
            });
        }
        Some(found)
    }

    /// The match of `query`, whose tokens are `query_tokens`, at the token at `index`, with the
    /// tokens before `end`.
    fn match_at(
        &self,
        index: usize,
        end: usize,
        query: &str,
        query_tokens: &[TextRange],
    ) -> Option<Found> {
        let query_text = |j: usize| {
            query_tokens
                .get(j)
                .and_then(|range| query.get(std::ops::Range::<usize>::from(*range)))
        };
        let start = self.tokens.get(index)?.range.start();
        let mut replaced = Vec::new();
        let (mut j, mut k) = (0, index);
        // `PERFORM` is written as `SELECT`, which is one byte shorter.
        let perform = query_text(0) == Some("SELECT") && self.is_keyword(index, "perform");
        if perform {
            replaced.push(Escape {
                statement: TextRange::up_to(TextSize::of("SELECT")),
                source: TextRange::up_to(TextSize::of("perform")),
            });
            (j, k) = (1, index + 1);
        }
        while let Some(text) = query_text(j) {
            if k >= end {
                return None;
            }
            if self.text(k) == text {
                j += 1;
                k += 1;
                continue;
            }
            // The `INTO target` of a SQL statement is blanked in its query.
            let token = self.tokens.get(k)?;
            if token.kind != Token::Into || !replaced.is_empty() {
                return None;
            }
            k = self.skip_into_target(k, end)?;
            let target = TextRange::new(token.range.start(), self.tokens.get(k)?.range.start())
                .checked_sub(start)?;
            replaced.push(Escape {
                statement: target,
                source: target,
            });
        }
        let range = TextRange::new(start, self.tokens.get(k.checked_sub(1)?)?.range.end());
        // The query is a copy of the body, so a match elsewhere with other whitespace or
        // comments isn't it.
        let len = TextSize::try_from(query.len()).ok()? + TextSize::from(u32::from(perform));
        (range.len() == len).then_some(Found { range, replaced })
    }

    /// The index of the token after the `INTO [STRICT] target` at `index`, which PL/pgSQL reads
    /// in [`read_into_target`]: a variable, or a list of them, each with its fields.
    ///
    /// [`read_into_target`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
    fn skip_into_target(&self, index: usize, end: usize) -> Option<usize> {
        let (_, after) = self.read_into_target(index, end)?;
        self.skip_comments(after, end)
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
                Some(comma) if self.text(comma) == "," => index = comma + 1,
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
                Some(dot) if self.text(dot) == "." => {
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

#[cfg(feature = "testing")]
impl PlpgsqlBody<'_> {
    /// The expressions of `locations` whose text in the body isn't their query, each with the
    /// text: the oracle of [`Self::locate`]. The text of an expression is its query, except for
    /// the parts that PL/pgSQL rewrites, see the module documentation.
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
            );
        expressions
            .filter_map(|expression| {
                let range = expression.statement.as_ref()?.range;
                let start = self
                    .offsets
                    .to_statement(range.start() - self.range.start());
                let end = self.offsets.to_statement(range.end() - self.range.start());
                let text = self
                    .value
                    .get(usize::from(start)..usize::from(end))
                    .unwrap_or_default();
                let query = expression.expr.query.as_str();
                (!Self::is_copy(query, text)).then(|| (query, text.to_owned()))
            })
            .collect()
    }

    /// Whether `query` is the query that PL/pgSQL makes of `text`.
    fn is_copy(query: &str, text: &str) -> bool {
        let query = query
            .strip_prefix(CASE_VARIABLE_PREFIX)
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
    use pgls_text_size::TextSize;

    use pgls_query::protobuf::p_lpg_sql_datum::Node as Datum;

    use super::{PlpgsqlBody, PlpgsqlLocations};

    /// The body of the one statement of `sql`, and the parse tree of its function.
    fn parse(sql: &str) -> (PlpgsqlBody<'_>, pgls_query::protobuf::PLpgSqlFunction) {
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).expect("a PL/pgSQL body");
        let function = pgls_query::parse_plpgsql(sql)
            .unwrap()
            .into_functions()
            .remove(0);
        (body, function)
    }

    /// The text of each statement, and of each of its expressions, `-` where there is none.
    fn statements(sql: &str) -> Vec<(String, Vec<String>)> {
        let (body, function) = parse(sql);
        let text = |range: Option<pgls_text_size::TextRange>| {
            range.map_or("-".to_string(), |range| sql[range].to_string())
        };
        body.locate(&function)
            .statements
            .into_iter()
            .map(|stmt| {
                (
                    text(stmt.range),
                    stmt.expressions
                        .iter()
                        .map(|expr| text(expr.statement.as_ref().map(|s| s.range)))
                        .collect(),
                )
            })
            .collect()
    }

    /// The expressions that were found, as their query and their text.
    fn expressions(sql: &str) -> Vec<(String, String)> {
        let (body, function) = parse(sql);
        let PlpgsqlLocations {
            statements,
            variables,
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
    fn counts_lines_at_newlines_only() {
        // A lone `\r` doesn't end a line for PL/pgSQL, `\r\n` does.
        let sql = "create function f() returns int language plpgsql as $$\r\nbegin\r  perform 1;\r\n  return 2;\r\nend $$";
        assert_eq!(
            statements(sql),
            owned(&[("perform 1;", &["perform 1"]), ("return 2;", &["2"]),])
        );
        let (body, _) = parse(sql);
        assert_eq!(
            body.statement_at(3, "RETURN").map(|range| &sql[range]),
            Some("return 2;")
        );
        assert_eq!(body.statement_at(5, "RETURN"), None);
        assert_eq!(body.statement_at(0, "RETURN"), None);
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
        // The arguments of a cursor are rewritten.
        assert_eq!(
            statements(sql),
            owned(&[
                ("open c(1);", &["-"]),
                ("for r in c(2) loop", &["-"]),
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
        let pgls_query::NodeEnum::CreateFunctionStmt(create_fn) = &ast else {
            panic!("{ast:?}");
        };
        let names: Vec<_> = body
            .parameter_names(create_fn)
            .into_iter()
            .map(|range| range.map(|range| &sql[range]))
            .collect();
        assert_eq!(
            names,
            [Some("a"), Some("\"B\""), None, Some("c"), Some("d")]
        );
    }

    /// The variables that the statements of `sql` name without an expression, by the name of
    /// the datum and the text that names it.
    fn named_variables(sql: &str) -> Vec<(String, &str)> {
        let (body, function) = parse(sql);
        let locations = body.locate(&function);
        let refname = |dno: usize| match &function.datums[dno].node {
            Some(Datum::Var(var)) => var.refname.clone(),
            Some(Datum::Rec(rec)) => rec.refname.clone(),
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
                ("r", "blk.r"),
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
                ("x", "x"),
                ("y", "y"),
                ("x", "x"),
                ("x", "x"),
                ("y", "y"),
                ("x", "x"),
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
        for lineno in [-1, 0] {
            assert_eq!(body.statement_at(lineno, "assignment"), None);
            assert!(body.find_expression("a", lineno).is_none());
        }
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
    fn maps_plpgsql_check_queries() {
        let sql = "create function f() returns setof int language plpgsql as $$
begin
  return query
    -- prüfen
    select missing_column from t;
end $$";
        let (body, _) = parse(sql);
        let query = body
            .find_expression("select missing_column from t", 3)
            .unwrap();
        assert_eq!(&sql[query.range], "select missing_column from t");
        let column = query.offsets.to_source(TextSize::of("select ")) + query.range.start();
        assert_eq!(
            body.token_at(column).map(|range| &sql[range]),
            Some("missing_column")
        );
        // Lines and queries that aren't in the body.
        assert!(
            body.find_expression("select missing_column from t", 9)
                .is_none()
        );
        assert!(body.find_expression("select other from t", 2).is_none());
        assert_eq!(
            body.statement_at(3, "RETURN QUERY")
                .map(|range| &sql[range]),
            Some("return query")
        );
        assert_eq!(
            body.statement_at(3, "assignment").map(|range| &sql[range]),
            Some("return query")
        );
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
        // The error names line 1, the token is the first `from` after it.
        let sql = "create function f() returns void language plpgsql as $$\nbegin\n  null; select from from;\nend $$";
        let start = sql.find("from").unwrap();
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).unwrap();
        let error = pgls_query::parse_plpgsql(sql).unwrap_err();
        assert_eq!(
            body.error_range(&error).map(std::ops::Range::<usize>::from),
            Some(start..start + 4)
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
}
