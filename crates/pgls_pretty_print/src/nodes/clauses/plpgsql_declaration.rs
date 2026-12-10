//! A declaration of a PL/pgSQL variable, record or cursor.

use pgls_query::Whitespace;
use pgls_query::protobuf::PLpgSqlExpr;
use pgls_statement_splitter::plpgsql::{PlpgsqlDeclaration, PlpgsqlDeclarationKind};
use pgls_text_size::TextRange;

use crate::nodes::prelude::*;

/// A token of a declaration as written.
struct Word {
    text: String,
    /// Whether whitespace precedes the token in the source, which the printer keeps as a space:
    /// joining two tokens could make one of them.
    space_before: bool,
    /// Whether the token is an unquoted name or keyword, which Postgres reads in any case.
    folds_case: bool,
}

impl Word {
    /// The tokens in `range` of the PL/pgSQL body that `e` emits, without comments.
    fn read(e: &EventEmitter, range: TextRange) -> Vec<Word> {
        let Some(body) = e.plpgsql_body() else {
            return Vec::new();
        };
        let (split, body) = (body.split(), body.value());
        split
            .tokens
            .get(split.token_index(range.start())..)
            .unwrap_or_default()
            .iter()
            .take_while(|token| token.range.end() <= range.end())
            .filter(|token| !token.is_comment())
            .filter_map(|token| {
                let text = body.get(std::ops::Range::<usize>::from(token.range))?;
                let space_before = body
                    .get(..usize::from(token.range.start()))?
                    .chars()
                    .next_back()
                    .is_some_and(|c| Whitespace::CHARS.contains(&c));
                Some(Word {
                    text: text.to_string(),
                    space_before,
                    folds_case: token.is_word() && !text.starts_with('"'),
                })
            })
            .collect()
    }
}

/// How the words of a declaration as written are cased.
#[derive(Clone, Copy)]
enum WordCase {
    /// The unquoted words of a type follow the type case.
    Type,
    /// As written.
    Written,
}

/// Emits a declaration and its `;`: `name [CONSTANT] type [COLLATE c] [NOT NULL] [:= value]` or
/// `name [[NO] SCROLL] CURSOR [(arguments)] FOR value`. The type, the collation and the arguments
/// are as written, from the body; `name` and `value`, the default or the query, are from the
/// tree.
pub(crate) fn emit_plpgsql_declaration(
    e: &mut EventEmitter,
    declaration: &PlpgsqlDeclaration,
    name: &str,
    value: Option<&PLpgSqlExpr>,
) {
    e.group_start();
    emit_plpgsql_name(e, name);
    match declaration.kind {
        PlpgsqlDeclarationKind::Cursor => {
            if let Some(scroll) = declaration.scroll {
                if !scroll {
                    e.space();
                    emit_keyword(e, "NO");
                }
                e.space();
                emit_keyword(e, "SCROLL");
            }
            e.space();
            emit_keyword(e, "CURSOR");
            if let Some(arguments) = declaration.arguments {
                e.space();
                let arguments = Word::read(e, arguments);
                emit_words(e, &arguments, WordCase::Written);
            }
            e.space();
            emit_keyword(e, "FOR");
            e.indent_start();
            e.line(LineType::SoftOrSpace);
            match value {
                Some(query) => emit_plpgsql_expr(e, query),
                None => debug_assert!(false, "cursor {name} has no query"),
            }
            e.indent_end();
        }
        _ => {
            if declaration.constant {
                e.space();
                emit_keyword(e, "CONSTANT");
            }
            e.space();
            let datatype = declaration
                .data_type
                .map(|range| Word::read(e, range))
                .unwrap_or_default();
            debug_assert!(!datatype.is_empty(), "variable {name} has no type");
            emit_words(e, &datatype, WordCase::Type);
            if let Some(collation) = declaration.collation {
                e.space();
                emit_keyword(e, "COLLATE");
                e.space();
                let collation = Word::read(e, collation);
                emit_words(e, &collation, WordCase::Written);
            }
            if declaration.not_null {
                e.space();
                emit_keywords(e, "NOT NULL");
            }
            if let Some(default) = value {
                e.space();
                e.token(TokenKind::IDENT(":=".to_string()));
                e.space();
                emit_plpgsql_expr(e, default);
            }
        }
    }
    e.group_end();
    e.token(TokenKind::SEMICOLON);
}

/// Emits tokens as written, with a space where the source has whitespace.
fn emit_words(e: &mut EventEmitter, words: &[Word], case: WordCase) {
    for (index, word) in words.iter().enumerate() {
        if index > 0 && word.space_before {
            e.space();
        }
        match case {
            WordCase::Type if word.folds_case => {
                e.token(TokenKind::TYPE_IDENT(word.text.clone()));
            }
            WordCase::Type | WordCase::Written => e.token(TokenKind::IDENT(word.text.clone())),
        }
    }
}
