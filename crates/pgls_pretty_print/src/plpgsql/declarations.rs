//! The declarations of the `DECLARE` sections of a PL/pgSQL body, as written.
//!
//! The tree of a function has the variables a block declares, but not their types as written:
//! without a catalog, `varchar(10)` loses its length and an unknown type reads as `record`. So the
//! printer writes the type, the collation and the arguments of a cursor from the tokens of the
//! declaration, and the rest from the tree.

use std::collections::{HashMap, HashSet};

use pgls_query::{
    Identifier,
    protobuf::{
        KeywordKind, PLpgSqlFunction, ScanToken, Token, p_lpg_sql_datum, p_lpg_sql_stmt::Node,
    },
};

/// A token of a declaration as written.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Word<'a> {
    pub text: &'a str,
    /// Whether whitespace precedes the token in the source, which the printer keeps as a space:
    /// joining two tokens could make one of them.
    pub space_before: bool,
    /// Whether the token is an unquoted name or keyword, which Postgres reads in any case.
    pub folds_case: bool,
}

/// A declaration of a variable, `name [CONSTANT] type [COLLATE c] [NOT NULL] [:= default];`, or of
/// a cursor, `name [[NO] SCROLL] CURSOR [(arguments)] FOR query;`. The default and the query are
/// in the tree. https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L506
#[derive(Debug)]
pub(crate) enum Declaration<'a> {
    Variable {
        constant: bool,
        datatype: Vec<Word<'a>>,
        collation: Vec<Word<'a>>,
        not_null: bool,
        has_default: bool,
    },
    Cursor {
        /// `SCROLL` or `NO SCROLL`, as written.
        scroll: Vec<Word<'a>>,
        /// The parenthesized argument list as written, if there is one.
        arguments: Vec<Word<'a>>,
    },
}

/// The declarations of a body, by the number of the variable they declare (`dno`).
#[derive(Debug, Default)]
pub(crate) struct Declarations<'a> {
    by_dno: HashMap<i32, Declaration<'a>>,
}

/// Why the declarations of a body can't be read, so that it stays as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnreadableDeclarations;

impl<'a> Declarations<'a> {
    /// The declarations of `body`, whose tokens are `tokens`, matched with the variables of
    /// `function`: the sections in the order they are written with the blocks that declare
    /// variables, and the declarations of a section with the variables of its block. Anything
    /// that doesn't match, like an `ALIAS`, which declares no variable, can't be read.
    pub(crate) fn read(
        body: &'a str,
        tokens: &[ScanToken],
        function: &PLpgSqlFunction,
    ) -> Result<Self, UnreadableDeclarations> {
        let tokens: Vec<_> = tokens
            .iter()
            .filter(|token| !token.is_comment())
            .map(|token| ScannedWord::of(token, body))
            .collect::<Option<_>>()
            .ok_or(UnreadableDeclarations)?;
        let sections = Self::sections(&tokens)?;

        let blocks = function
            .action
            .iter()
            .chain(function.statements().filter_map(|stmt| match &stmt.node {
                Some(Node::StmtBlock(block)) => Some(block),
                _ => None,
            }));
        let cursor_arguments = Self::cursor_arguments(function);
        let declared = blocks
            .map(|block| {
                block
                    .initvarnos
                    .iter()
                    .copied()
                    .filter(|dno| !cursor_arguments.contains(dno))
                    .collect::<Vec<_>>()
            })
            .filter(|dnos| !dnos.is_empty());

        let mut by_dno = HashMap::new();
        let mut sections = sections.into_iter();
        for dnos in declared {
            let section = sections.next().ok_or(UnreadableDeclarations)?;
            if section.len() != dnos.len() {
                return Err(UnreadableDeclarations);
            }
            for (dno, (name, declaration)) in dnos.into_iter().zip(section) {
                let datum = usize::try_from(dno)
                    .ok()
                    .and_then(|index| function.datums.get(index))
                    .and_then(|datum| datum.node.as_ref());
                let matches = match (datum, &declaration) {
                    (
                        Some(p_lpg_sql_datum::Node::Var(var)),
                        Declaration::Variable { has_default, .. },
                    ) => {
                        var.refname == name
                            && var.cursor_explicit_expr.is_none()
                            && var.default_val.is_some() == *has_default
                    }
                    (Some(p_lpg_sql_datum::Node::Var(var)), Declaration::Cursor { .. }) => {
                        var.refname == name && var.cursor_explicit_expr.is_some()
                    }
                    (
                        Some(p_lpg_sql_datum::Node::Rec(rec)),
                        Declaration::Variable { has_default, .. },
                    ) => rec.refname == name && rec.default_val.is_some() == *has_default,
                    _ => false,
                };
                if !matches {
                    return Err(UnreadableDeclarations);
                }
                by_dno.insert(dno, declaration);
            }
        }
        if sections.next().is_some() {
            return Err(UnreadableDeclarations);
        }
        Ok(Self { by_dno })
    }

    /// The declaration of the variable `dno`.
    pub(crate) fn get(&self, dno: i32) -> Option<&Declaration<'a>> {
        self.by_dno.get(&dno)
    }

    /// The variables of `function` that are arguments of a cursor, which its declaration
    /// declares.
    pub(crate) fn cursor_arguments(function: &PLpgSqlFunction) -> HashSet<i32> {
        function
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(p_lpg_sql_datum::Node::Var(var)) if var.cursor_explicit_argrow >= 0 => {
                    usize::try_from(var.cursor_explicit_argrow).ok()
                }
                _ => None,
            })
            .filter_map(|argrow| match &function.datums.get(argrow)?.node {
                Some(p_lpg_sql_datum::Node::Row(row)) => Some(row),
                _ => None,
            })
            .flat_map(|row| row.fields.iter().map(|field| field.varno))
            .collect()
    }

    /// The `DECLARE` sections of a body, each with the name and the declaration of each of its
    /// declarations, the empty ones left out. A `DECLARE` starts a section where a statement
    /// can start, and the section ends at the `BEGIN` where a declaration could start.
    fn sections(
        tokens: &[ScannedWord<'a>],
    ) -> Result<Vec<Vec<(String, Declaration<'a>)>>, UnreadableDeclarations> {
        let mut sections = Vec::new();
        let mut index = 0;
        // Ends: every iteration moves past at least one token.
        while let Some(token) = tokens.get(index) {
            let starts_statement = match index.checked_sub(1).and_then(|i| tokens.get(i)) {
                None => true,
                Some(previous) => {
                    previous.token == Token::Ascii59
                        || (previous.token == Token::Op && previous.word.text == ">>")
                        || ["begin", "then", "else", "loop"]
                            .iter()
                            .any(|keyword| previous.is(keyword))
                }
            };
            index += 1;
            if !(starts_statement && token.is("declare")) {
                continue;
            }
            let mut declarations = Vec::new();
            loop {
                let first = tokens.get(index).ok_or(UnreadableDeclarations)?;
                if first.is("begin") {
                    break;
                }
                // PL/pgSQL accepts a `DECLARE` among the declarations and ignores it.
                if first.is("declare") {
                    index += 1;
                    continue;
                }
                let start = index;
                let mut depth = 0usize;
                loop {
                    let token = tokens.get(index).ok_or(UnreadableDeclarations)?;
                    match token.token {
                        Token::Ascii40 | Token::Ascii91 => depth += 1,
                        Token::Ascii41 | Token::Ascii93 => depth = depth.saturating_sub(1),
                        Token::Ascii59 if depth == 0 => break,
                        _ => {}
                    }
                    index += 1;
                }
                let declaration = tokens.get(start..index).ok_or(UnreadableDeclarations)?;
                declarations.push(Self::declaration(declaration)?);
                // The `;`.
                index += 1;
            }
            if !declarations.is_empty() {
                sections.push(declarations);
            }
        }
        Ok(sections)
    }

    /// The name and the declaration of the tokens of a declaration, without its `;`.
    fn declaration(
        tokens: &[ScannedWord<'a>],
    ) -> Result<(String, Declaration<'a>), UnreadableDeclarations> {
        let [name, rest @ ..] = tokens else {
            return Err(UnreadableDeclarations);
        };
        if !matches!(name.token, Token::Ident) && name.keyword == KeywordKind::NoKeyword {
            return Err(UnreadableDeclarations);
        }
        let name = Identifier::new(name.word.text).name();

        let words = |tokens: &[ScannedWord<'a>]| tokens.iter().map(|token| token.word).collect();
        let cursor = rest
            .iter()
            .take(3)
            .position(|token| token.is("cursor"))
            .filter(|&position| match rest.get(..position) {
                Some([]) => true,
                Some([scroll]) => scroll.is("scroll"),
                Some([no, scroll]) => no.is("no") && scroll.is("scroll"),
                _ => false,
            });
        if let Some(position) = cursor {
            let scroll = rest.get(..position).ok_or(UnreadableDeclarations)?;
            let after = rest.get(position + 1..).ok_or(UnreadableDeclarations)?;
            let arguments = match after.first() {
                Some(open) if open.token == Token::Ascii40 => {
                    let mut depth = 0usize;
                    let close = after
                        .iter()
                        .position(|token| {
                            match token.token {
                                Token::Ascii40 => depth += 1,
                                Token::Ascii41 => depth = depth.saturating_sub(1),
                                _ => return false,
                            }
                            depth == 0
                        })
                        .ok_or(UnreadableDeclarations)?;
                    after.get(..=close).ok_or(UnreadableDeclarations)?
                }
                _ => &[],
            };
            let is_for = after
                .get(arguments.len())
                .is_some_and(|token| token.is("for") || token.is("is"));
            if !is_for {
                return Err(UnreadableDeclarations);
            }
            return Ok((
                name,
                Declaration::Cursor {
                    scroll: words(scroll),
                    arguments: words(arguments),
                },
            ));
        }

        if rest.first().is_some_and(|token| token.is("alias")) {
            return Err(UnreadableDeclarations);
        }
        let constant = rest.first().is_some_and(|token| token.is("constant"));
        let rest = rest.get(usize::from(constant)..).unwrap_or_default();
        // Where the type ends, like `read_datatype`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2867
        let ends_type = |token: &ScannedWord<'_>| {
            matches!(token.token, Token::ColonEquals | Token::Ascii61)
                || ["collate", "not", "default"]
                    .iter()
                    .any(|keyword| token.is(keyword))
        };
        let type_end = rest.iter().position(ends_type).unwrap_or(rest.len());
        let (datatype, mut rest) = rest.split_at(type_end);
        if datatype.is_empty() {
            return Err(UnreadableDeclarations);
        }
        let mut collation: &[ScannedWord<'a>] = &[];
        if rest.first().is_some_and(|token| token.is("collate")) {
            let tail = rest.get(1..).unwrap_or_default();
            let end = tail
                .iter()
                .position(|token| {
                    matches!(token.token, Token::ColonEquals | Token::Ascii61)
                        || token.is("not")
                        || token.is("default")
                })
                .unwrap_or(tail.len());
            (collation, rest) = tail.split_at(end);
            if collation.is_empty() {
                return Err(UnreadableDeclarations);
            }
        }
        let not_null = match rest {
            [not, null, ..] if not.is("not") && null.is("null") => {
                rest = rest.get(2..).unwrap_or_default();
                true
            }
            _ => false,
        };
        let has_default = match rest.first() {
            None => false,
            Some(key) if matches!(key.token, Token::ColonEquals | Token::Ascii61) => true,
            Some(key) if key.is("default") => true,
            Some(_) => return Err(UnreadableDeclarations),
        };
        Ok((
            name,
            Declaration::Variable {
                constant,
                datatype: words(datatype),
                collation: words(collation),
                not_null,
                has_default,
            },
        ))
    }
}

/// A token of a body with what the reading of the declarations needs.
#[derive(Debug, Clone, Copy)]
struct ScannedWord<'a> {
    word: Word<'a>,
    token: Token,
    keyword: KeywordKind,
}

impl<'a> ScannedWord<'a> {
    /// The token `token` of `body`. `None` if its range isn't in the body.
    fn of(token: &ScanToken, body: &'a str) -> Option<Self> {
        let text = token.text(body)?;
        let start = usize::try_from(token.start).ok()?;
        let space_before = body
            .get(..start)
            .and_then(|before| before.chars().next_back())
            .is_some_and(char::is_whitespace);
        let keyword = token.keyword_kind();
        let folds_case = (token.token() == Token::Ident && !text.starts_with('"'))
            || keyword != KeywordKind::NoKeyword;
        Some(Self {
            word: Word {
                text,
                space_before,
                folds_case,
            },
            token: token.token(),
            keyword,
        })
    }

    /// Whether the token is the word `keyword`, unquoted, in any case.
    fn is(&self, keyword: &str) -> bool {
        self.word.folds_case && self.word.text.eq_ignore_ascii_case(keyword)
    }
}
