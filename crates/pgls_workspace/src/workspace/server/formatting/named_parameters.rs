//! Puts named parameters back into a printed statement.

use std::collections::HashSet;

/// Put psql named parameters back where the formatter printed their placeholders, and then the
/// text of the file in place of the placeholders of `tagged`, see [`pgls_templating::Tagged`].
///
/// The parser only ever sees placeholders, so the printed statement carries `$1`, `':fname'` or a
/// bare identifier instead of `:id`, `:'fname'` or `:raw_data`. Substitution happens on the token
/// stream so that a `$1` inside a string literal is left alone, and the result is proven by
/// converting it back and comparing the normalized ASTs and the string placeholders, and the ASTs
/// of the text as written when that parses too: a statement that does not survive that round
/// trip is reported as unrestorable and kept as it was written.
pub(super) fn restore_named_parameters(
    original: &str,
    formatted: &str,
    original_ast: &pgls_query::NodeEnum,
    tagged: Option<&pgls_templating::Tagged>,
) -> Option<String> {
    use pgls_lexer::{Lexer, SyntaxKind};

    let conversion = pgls_lexer::convert_to_positional_params_with_metadata(original);

    if conversion.identifier_replacements.is_empty()
        && conversion.value_replacements.is_empty()
        && conversion.string_replacements.is_empty()
    {
        return match tagged {
            Some(tagged) => tagged.restore(formatted),
            None => Some(formatted.to_string()),
        };
    }

    if !conversion.restorable {
        return None;
    }

    // libpg_query reads a named parameter after a type name, like psql's `at :x`, as the typed
    // literal `at $1`, which the printer writes as `cast(:x as at)`. psql writes the value of the
    // variable there, like the alias of `at foo`, which the cast would read differently.
    if original_ast
        .literal_parameters()
        .any(|param| conversion.replaces_value(param.number))
    {
        return None;
    }

    // A statement holds no COPY data, see [`Lexer::without_copy_data`].
    let lexed = Lexer::without_copy_data(formatted).lex();
    let mut restored = String::with_capacity(formatted.len());

    for (idx, kind) in lexed.tokens().enumerate() {
        if kind == SyntaxKind::EOF {
            break;
        }

        let text = lexed.text(idx);

        let replacement = match kind {
            SyntaxKind::IDENT => conversion.identifier_replacements.get(text),
            SyntaxKind::STRING | SyntaxKind::DOLLAR_QUOTED_STRING => {
                conversion.string_replacement(kind, text)
            }
            SyntaxKind::POSITIONAL_PARAM => text
                .trim_start_matches('$')
                .parse::<usize>()
                .ok()
                .and_then(|index| conversion.value_replacements.get(&index)),
            _ => None,
        };

        match replacement {
            Some(source_text) => restored.push_str(source_text),
            None => restored.push_str(text),
        }
    }

    // A string placeholder that the printer joined with the strings that continue it isn't
    // restored, but parses the same, so the placeholders are compared as well. So are the
    // parameters as written: one that ran into the name before it, like psql's `:f` in `T:f`,
    // converted to the name `T$1`, which the printer writes as `"t$1"`, or a `$2` of the text in
    // `$2 - $u`, where `$u` is converted to `$2` too and put back in its place. They are compared
    // by their text, in any order, since the printer may move a clause.
    let reconverted = pgls_lexer::convert_to_positional_params_with_metadata(&restored);
    // An `@name` that the conversion reads as the operator `@`, like in `a @b`, isn't one.
    let converted: HashSet<&str> = conversion
        .value_replacements
        .values()
        .chain(conversion.identifier_replacements.values())
        .map(String::as_str)
        .collect();
    let parameters = |text: &str| {
        let lexed = Lexer::without_copy_data(text).lex();
        let mut parameters: Vec<String> = lexed
            .tokens()
            .enumerate()
            .filter(|(idx, kind)| match kind {
                SyntaxKind::POSITIONAL_PARAM => true,
                SyntaxKind::NAMED_PARAM => converted.contains(lexed.text(*idx)),
                _ => false,
            })
            .map(|(idx, _)| lexed.text(idx).to_string())
            .collect();
        parameters.sort_unstable();
        parameters
    };
    if reconverted.string_replacements != conversion.string_replacements
        || parameters(&restored) != parameters(original)
    {
        return None;
    }
    let reparsed = pgls_query::parse(&reconverted.sql).ok()?;
    let mut restored_ast = reparsed.into_root()?;
    let mut expected_ast = original_ast.clone();
    pgls_pretty_print::normalize_ast(&mut restored_ast);
    pgls_pretty_print::normalize_ast(&mut expected_ast);
    if restored_ast != expected_ast {
        return None;
    }

    // Postgres may also read the statement as written, with an `@name` as the prefix operator
    // `@` applied to `name`: `@a::int` is `@(a::int)`, so `cast(@a as int)` would mean something
    // else. The restored statement has to parse the same under that reading as well. The tags of
    // a host are plain names there, since `$pgls_t0` doesn't parse as written.
    //
    // With the tags as names, a placeholder is a name, like the host's value: libpg_query reads
    // `at $1` as the typed literal `at '...'`, but `at U%d` is the column `at` with an alias. A
    // statement that only parses with its other named parameters converted, like `$P`, is read
    // that way.
    let readable = |text: &str| match tagged {
        Some(_) => pgls_templating::Tagged::readable(text),
        None => text.to_string(),
    };
    let written = pgls_query::parse(&readable(original))
        .ok()
        .and_then(|p| p.into_root())
        .map(|ast| (ast, false))
        .or_else(|| {
            tagged?;
            let converted = pgls_lexer::convert_to_positional_params(&readable(original));
            Some((pgls_query::parse(&converted).ok()?.into_root()?, true))
        });
    if let Some((mut written_ast, converted)) = written {
        let restored_text = readable(&restored);
        let restored_text = if converted {
            pgls_lexer::convert_to_positional_params(&restored_text)
        } else {
            restored_text
        };
        let mut restored_ast = pgls_query::parse(&restored_text).ok()?.into_root()?;
        // The formatted body of a function or `DO` block, which `original_ast` has, see
        // `sql_function::set_formatted_fn_body`.
        if let (Some(body), Some(formatted_body)) =
            (written_ast.string_body_mut(), original_ast.string_body())
        {
            *body = formatted_body.to_string();
        }
        pgls_pretty_print::normalize_ast(&mut written_ast);
        pgls_pretty_print::normalize_ast(&mut restored_ast);
        if restored_ast != written_ast {
            return None;
        }
    }

    // The text of the file in place of the placeholders of a host, after the checks above, which
    // compare the statement with its tags.
    match tagged {
        Some(tagged) => tagged.restore(&restored),
        None => Some(restored),
    }
}
