//! Keywords, identifiers and literals: when a name needs quotes, and how a string is quoted.

use pgls_query::{Identifier, protobuf::String as PgString};
use pgls_tokenizer::NamePosition;

use crate::{TokenKind, emitter::EventEmitter};

pub(crate) fn emit_string_literal(e: &mut EventEmitter, n: &PgString) {
    e.group_start();
    emit_single_quoted_str(e, &n.sval);
    e.group_end();
}

pub(crate) fn emit_string_identifier(e: &mut EventEmitter, n: &PgString) {
    e.group_start();
    emit_identifier(e, &n.sval);
    e.group_end();
}

pub(crate) fn emit_identifier(e: &mut EventEmitter, value: &str) {
    let value = e.source_identifier(value);
    let escaped = value.replace('"', "\"\"");
    e.token(TokenKind::IDENT(format!("\"{escaped}\"")));
}

/// Emit an identifier, adding quotes only if necessary.
/// Quotes are needed if the identifier:
/// - Contains special characters (space, punctuation, etc.)
/// - Is a SQL keyword
/// - Starts with a digit
/// - Contains uppercase letters (to preserve case)
///
/// Empty strings are ignored to match existing behaviour.
pub(crate) fn emit_identifier_maybe_quoted(e: &mut EventEmitter, value: &str) {
    if value.is_empty() {
        return;
    }

    let value = e.source_identifier(value).to_string();
    if NamePosition::ColId.needs_quotes(&value) {
        emit_identifier(e, &value);
    } else {
        e.token(TokenKind::IDENT(value));
    }
}

/// Emits a name that may be any word, keywords included, adding quotes only if necessary. The
/// grammar spells it as `ColLabel`: an option name (`def_elem`, `reloption_elem`) or the last part
/// of a qualified function name, for instance.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17655
pub(crate) fn emit_label_maybe_quoted(e: &mut EventEmitter, value: &str) {
    if value.is_empty() {
        return;
    }

    let value = e.source_identifier(value).to_string();
    if NamePosition::ColLabel.needs_quotes(&value) {
        emit_identifier(e, &value);
    } else {
        e.token(TokenKind::IDENT(value));
    }
}

/// Emits a string that the grammar takes as a word or a string constant, both of which give the
/// same string: a language (`NonReservedWord_or_Sconst`), a trigger argument (`TriggerFuncArg`) or
/// a `SET` value (`var_value`). It is a word only if it needs no quotes and fits in an identifier:
/// the parser cuts a longer word down to 63 bytes, but keeps a string constant whole.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L1092
///
/// A word that the parser cut down is written as it was, unless that spelling needs quotes, like
/// one whose cut-off end holds a `$`: then it's written as the parser cut it, which reads the same.
pub(crate) fn emit_word_or_string(e: &mut EventEmitter, value: &str) {
    if value.len() > Identifier::NAME_BYTES_MAX || NamePosition::NonReservedWord.needs_quotes(value)
    {
        emit_single_quoted_str(e, value);
        return;
    }
    let word = e.source_identifier(value);
    let word = if NamePosition::NonReservedWord.needs_quotes(word) {
        value
    } else {
        word
    };
    e.token(TokenKind::IDENT(word.to_string()));
}

/// Emits a type name part, honouring `type_case` when the name can be written unquoted.
///
/// A name that needs quotes keeps its own spelling: `"MyType"` and `"MYTYPE"` are two different
/// types in PostgreSQL, so casing it would change which type is referenced.
pub(crate) fn emit_type_identifier_maybe_quoted(e: &mut EventEmitter, value: &str) {
    if value.is_empty() {
        return;
    }

    let value = e.source_identifier(value).to_string();
    if NamePosition::NonReservedWord.needs_quotes(&value) {
        emit_identifier(e, &value);
    } else {
        e.token(TokenKind::TYPE_IDENT(value));
    }
}

/// Emits a word the grammar reads case-insensitively in the keyword case. It need not be a
/// keyword: option and privilege names such as `usage` are plain words, which the parser cuts
/// down to 63 bytes like any identifier.
pub(crate) fn emit_keyword(e: &mut EventEmitter, word: &str) {
    match TokenKind::from_keyword(word) {
        Some(keyword) => e.token(keyword),
        None => {
            let word = e.source_identifier(word).to_string();
            e.token(TokenKind::WORD(word));
        }
    }
}

/// Emits a word that the grammar reads as a name in `position`, like an option or a privilege
/// name, in the keyword case like [`emit_keyword`], or quoted if it needs quotes there, like
/// `")"`.
pub(crate) fn emit_keyword_or_quoted(e: &mut EventEmitter, word: &str, position: NamePosition) {
    if position.needs_quotes(word) {
        emit_identifier(e, word);
    } else {
        emit_keyword(e, word);
    }
}

/// Emits words separated by spaces, such as `ACCESS EXCLUSIVE`, in the keyword case.
pub(crate) fn emit_keywords(e: &mut EventEmitter, words: &str) {
    for (index, word) in words.split(' ').enumerate() {
        if index > 0 {
            e.space();
        }
        emit_keyword(e, word);
    }
}

pub(crate) fn emit_single_quoted_str(e: &mut EventEmitter, value: &str) {
    let escaped = value.replace('\'', "''");
    e.token(TokenKind::STRING(format!("'{escaped}'")));
}

/// Emits a function or `DO` body, dollar-quoted with `$$` so that every body in a file reads the
/// same, or with `$body$` when the body itself contains `$$`. Only the quotes change: the body is
/// written byte for byte, since Postgres stores it as the source of the function.
pub(crate) fn emit_body_literal(e: &mut EventEmitter, value: &str) {
    let tag = dollar_quote_tag(value);
    e.token(TokenKind::DOLLAR_QUOTE_DELIMITER(tag.clone()));
    e.token(TokenKind::DOLLAR_QUOTE_BODY(value.to_string()));
    e.token(TokenKind::DOLLAR_QUOTE_DELIMITER(tag));
}

/// The first of `$$`, `$body$`, `$body1$`, `$body2$`, ... that can quote `body`.
fn dollar_quote_tag(body: &str) -> String {
    for tag in ["$$", "$body$"] {
        if can_dollar_quote(body, tag) {
            return tag.to_string();
        }
    }
    // Ends: the body contains fewer numbered tags than it has bytes.
    let mut number: u64 = 1;
    loop {
        let tag = format!("$body{number}$");
        if can_dollar_quote(body, &tag) {
            return tag;
        }
        number += 1;
    }
}

/// Whether `value` can be quoted with `tag`: the first occurrence of the tag after the opening one
/// must be the closing one.
fn can_dollar_quote(value: &str, tag: &str) -> bool {
    format!("{value}{tag}").find(tag) == Some(value.len())
}

/// Emits a name that PL/pgSQL reads outside the SQL of a function, like a variable or a label,
/// quoted if it needs quotes there.
pub(crate) fn emit_plpgsql_name(e: &mut EventEmitter, name: &str) {
    if NamePosition::Plpgsql.needs_quotes(name) {
        emit_identifier(e, name);
    } else {
        e.token(TokenKind::IDENT(name.to_string()));
    }
}

/// Emits text as written, like SQL whose comments its tree doesn't keep. A `--` comment at its end
/// runs to the end of the line, so a line break follows it.
pub(crate) fn emit_verbatim(e: &mut EventEmitter, text: &str) {
    e.token(TokenKind::IDENT(text.to_string()));
    let ends_in_line_comment = pgls_query::scan(text).ok().is_some_and(|scan| {
        scan.tokens
            .last()
            .is_some_and(|token| token.token() == pgls_query::protobuf::Token::SqlComment)
    });
    if ends_in_line_comment {
        e.line(crate::emitter::LineType::Hard);
    }
}

/// Emits the name of a setting (`var_name`), which the parser joins from its parts with `.`, quoting
/// the parts that need it as a `ColId`. One quoted name would be cut to 63 bytes as a whole.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1807
pub(crate) fn emit_variable_name(e: &mut EventEmitter, name: &str) {
    // A dot that would leave a part empty was written inside a quoted part, as in `"a."` or
    // `"a.".b`: an empty part would print as `""`, which doesn't parse.
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut segments = name.split('.').peekable();
    while let Some(segment) = segments.next() {
        part.push_str(segment);
        match segments.peek() {
            Some(next) if part.is_empty() || next.is_empty() => part.push('.'),
            _ => parts.push(std::mem::take(&mut part)),
        }
    }

    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            e.token(TokenKind::DOT);
        }
        if NamePosition::ColId.needs_quotes(part) {
            emit_identifier(e, part);
        } else {
            e.token(TokenKind::IDENT(part.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::KeywordCase;
    use crate::renderer::{RenderConfig, Renderer};

    fn render(value: &str, type_case: KeywordCase) -> String {
        let mut emitter = EventEmitter::new(Default::default());
        emit_type_identifier_maybe_quoted(&mut emitter, value);

        let mut output = String::new();
        let config = RenderConfig {
            type_case,
            ..Default::default()
        };
        let mut renderer = Renderer::new(&mut output, config);
        renderer.render(emitter.events).expect("render");
        output
    }

    #[test]
    fn an_unquoted_type_name_follows_the_type_case() {
        assert_eq!(render("object_id", KeywordCase::Upper), "OBJECT_ID");
        assert_eq!(render("object_id", KeywordCase::Lower), "object_id");
    }

    #[test]
    fn a_type_name_needing_quotes_keeps_its_own_case() {
        assert_eq!(render("MyType", KeywordCase::Upper), "\"MyType\"");
        assert_eq!(render("OBJECT_ID", KeywordCase::Lower), "\"OBJECT_ID\"");
    }
}
