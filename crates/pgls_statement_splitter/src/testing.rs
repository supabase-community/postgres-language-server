//! The splitter compared with Postgres' parser and grammar, for the corpus check, the fuzz target
//! `splitter_vs_parser` and the sweeps over the regression statements, and the PL/pgSQL splitter
//! with PL/pgSQL's parse tree.

use pgls_lexer::KeywordCategory;
use pgls_pretty_print::normalize_ast;
use pgls_query::Identifier;
use pgls_query::protobuf::{
    PLpgSqlFunction, PLpgSqlStmt, Token, p_lpg_sql_datum, p_lpg_sql_stmt::Node,
};
use pgls_query::{LrParser, NodeEnum};
use pgls_text_size::TextSize;

use crate::SplitResult;
use crate::plpgsql::{
    PlpgsqlDeclarationKind, PlpgsqlKeyword, PlpgsqlPieceKind, PlpgsqlSplit, PlpgsqlStatementKind,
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
    /// [`SplitResult::certain_cuts`], but no statement of the splitter starts. `None` if there's
    /// none, and for text with COPY data, which Postgres doesn't scan.
    ///
    /// This is exact: a statement keyword where every reading cuts can only continue a statement
    /// that doesn't parse. It says nothing about text with no such reading, e.g. a half-written
    /// statement, or one that only an action of `gram.y` rejects, where where to cut is recovery
    /// policy. Its counterpart for text that parses as a whole, which has a reading without any
    /// cut, is [`SplitResult::parser_difference`].
    ///
    /// The splitter cuts before a statement keyword after a complete statement by design, even
    /// where Postgres reads it as a bare column label, see [`SplitResult::has_bare_label_cut`]. So
    /// the readings are those of the text between such cuts, e.g. of `SELECT,I ALL SELECT` in
    /// `SELECT g SELECT,I ALL SELECT`, which has none, rather than `SELECT g AS select, i AS all`
    /// and `SELECT`.
    pub fn missed_cut(&self, sql: &str) -> Option<TextSize> {
        if !self.copy_data.is_empty() {
            return None;
        }
        let mut from = TextSize::from(0);
        self.bare_label_cuts(sql)
            .chain(std::iter::once(TextSize::of(sql)))
            .flat_map(|to| {
                let part = sql
                    .get(usize::from(from)..usize::from(to))
                    .unwrap_or_default();
                let offset = from;
                from = to;
                Self::certain_cuts(part)
                    .into_iter()
                    .map(move |start| start + offset)
            })
            .find(|&start| {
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
    ///
    /// [`LrParser`] doesn't run the actions of `gram.y`, so it accepts statements that one of them
    /// rejects, like the role option `_` in `ALTER USER u _`. The cuts are certain only if
    /// Postgres' parser accepts the statements of one of the readings, actions included; then
    /// every reading it accepts is among the readings and has the cuts.
    fn certain_cuts(sql: &str) -> Vec<TextSize> {
        let Some(tokens) = LrParser::tokens(sql) else {
            return Vec::new();
        };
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
            if readings.len() > READINGS_MAX {
                tracing::warn!(
                    "certain_cuts: more than {READINGS_MAX} readings at once, no cut is certain"
                );
                return Vec::new();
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
            return Vec::new();
        }
        certain
            .unwrap_or_default()
            .into_iter()
            .filter_map(start)
            .collect()
    }
}

impl PlpgsqlSplit {
    /// Where the statements and declarations differ from `function`, the tree libpg_query
    /// compiled from `body`, one line each: the statements of [`PLpgSqlFunction::statements`]
    /// with a line, by kind and line, and the variables that the `DECLARE` section of each block
    /// declares (`initvarnos`), by name and line. `NULL;`, which PL/pgSQL drops, and the
    /// outermost block aren't statements of the tree, unless PL/pgSQL wraps it in a block of its
    /// own, on line 0, because it has an exception handler or a label ([`add_dummy_return`]). The
    /// oracle of the regression tests.
    ///
    /// [`add_dummy_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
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
            .filter_map(|stmt| Some((Self::tree_kind(stmt)?, usize::try_from(stmt.lineno()).ok()?)))
            .collect();
        let statements: Vec<(PlpgsqlStatementKind, usize)> = self
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(index, piece)| match piece.kind {
                PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Null) => None,
                PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block) => {
                    // A block is on the line of its `BEGIN`.
                    let begin = self.pieces.iter().find(|keyword| {
                        keyword.parent == Some(index)
                            && keyword.kind == PlpgsqlPieceKind::Keyword(PlpgsqlKeyword::Begin)
                    })?;
                    (piece.parent.is_some() || wrapped)
                        .then(|| (PlpgsqlStatementKind::Block, line(begin.range.start())))
                }
                PlpgsqlPieceKind::Statement(kind) => Some((kind, line(piece.range.start()))),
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

    /// The kind of a statement of the tree.
    fn tree_kind(stmt: &PLpgSqlStmt) -> Option<PlpgsqlStatementKind> {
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

#[cfg(test)]
mod tests {
    use pgls_text_size::{TextRange, TextSize};

    use crate::{SplitResult, split};

    /// `ALTER USER u _` only fails in an action of `gram.y`, which rejects the role option `_`,
    /// so no reading of `SELECT ALTER USER u _` parses and no cut is certain. With a role option
    /// Postgres knows, the cut before `ALTER` is. Found by the `splitter_vs_parser` fuzz target.
    #[test]
    fn no_certain_cut_before_a_statement_an_action_rejects() {
        assert_eq!(
            SplitResult::certain_cuts("SELECT ALTER USER u LOGIN"),
            [TextSize::from(7)]
        );
        assert_eq!(SplitResult::certain_cuts("SELECT ALTER USER u _"), []);
        let sql = "SELECT ALTER USER E _";
        assert_eq!(split(sql).missed_cut(sql), None);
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
            assert_eq!(SplitResult::certain_cuts(sql).len(), 1, "{sql:?}");
            assert_eq!(split(sql).missed_cut(sql), None, "{sql:?}");
        }
        // A cut that is certain in the text after such a cut is still reported.
        let sql = "SELECT g SELECT x FROM t SELECT";
        let mut result = split(sql);
        result.ranges = vec![
            TextRange::new(0.into(), 8.into()),
            TextRange::new(9.into(), TextSize::of(sql)),
        ];
        assert_eq!(result.missed_cut(sql), Some(TextSize::from(25)));
    }
}
