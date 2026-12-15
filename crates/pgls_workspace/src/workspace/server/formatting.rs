//! Formatting of a document. Each statement is printed on its own, and the text between the
//! statements is kept, since the parser drops comments.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use pgls_analyser::STOP_CHECK_INTERVAL;
use pgls_diagnostics::{DiagnosticExt, serde::Diagnostic as SDiagnostic};
use pgls_pretty_print::{FormatConfig, FormatStatementParams, PlpgsqlRefusal};
use pgls_text_size::{TextRange, TextSize};

use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_templating::Template;

use super::{StatementId, document::Document, sql_function};
use crate::{
    WorkspaceError,
    diagnostics::PlpgsqlBodyLeftAsWritten,
    features::format::{PullFormattingResult, StatementFormatResult},
    settings::FormatterSettings,
};

fn format_config(settings: &FormatterSettings) -> FormatConfig {
    FormatConfig {
        line_width: settings.line_width as usize,
        indent_size: settings.indent_size as usize,
        indent_style: settings.indent_style.into(),
        keyword_case: settings.keyword_case.into(),
        constant_case: settings.constant_case.into(),
        type_case: settings.type_case.into(),
        comma_style: settings.comma_style.into(),
        logical_operator_placement: settings.logical_operator_placement.into(),
        layout: settings.layout.into(),
        values_row_layout: settings.values_row_layout.into(),
        cast_style: settings.cast_style.into(),
        clause_body_style: settings.clause_body_style.into(),
        isolate_semicolon: settings.isolate_semicolon,
        function_argument_groups: settings
            .function_argument_groups
            .iter()
            .map(|(name, size)| (name.to_lowercase(), usize::from(size.get())))
            .collect(),
    }
}

/// Formats the statements of `doc`, or only those that intersect `range`. `path` is the path of
/// the document in diagnostics.
///
/// `None` if `should_stop` stopped it, e.g. because the document changed or the request was
/// cancelled. It is checked every [`STOP_CHECK_INTERVAL`] statements that are parsed or
/// formatted.
pub(super) fn format_document(
    doc: &Document,
    settings: &FormatterSettings,
    range: Option<TextRange>,
    path: &str,
    should_stop: &dyn Fn() -> bool,
) -> Option<PullFormattingResult> {
    let config = format_config(settings);
    let mut visited = 0usize;
    let mut stops = || {
        visited += 1;
        visited.is_multiple_of(STOP_CHECK_INTERVAL) && should_stop()
    };

    let mut diagnostics = Vec::new();
    let mut statements = Vec::new();
    let mut formatted_output = String::new();

    let mut format_candidates = Vec::new();
    // The statements of PL/pgSQL bodies are left as written.
    for stmt in doc.statements().filter(|stmt| !stmt.is_plpgsql()) {
        if stops() {
            return None;
        }
        let ast_result = doc.parse(&stmt);
        format_candidates.push((stmt, ast_result));
    }
    let mut formatted_sql_fn_bodies = HashMap::new();

    // Only format SQL function bodies if skip_fn_bodies is false, like PL/pgSQL bodies below. A
    // body with several statements is left as written.
    if !settings.skip_fn_bodies {
        let mut statements_per_body: HashMap<StatementId, usize> = HashMap::new();
        for (stmt, _) in &format_candidates {
            if let Some(parent_id) = stmt.id().parent() {
                *statements_per_body.entry(parent_id).or_default() += 1;
            }
        }
        for (stmt, ast_result) in &format_candidates {
            let Some(parent_id) = stmt.id().parent() else {
                continue;
            };

            // A body with placeholders is kept as written, so that the strings with them stay
            // the same.
            if statements_per_body.get(&parent_id) != Some(&1)
                || doc.touches_placeholder(stmt.range())
            {
                continue;
            }
            if stops() {
                return None;
            }

            let Ok(ast) = &**ast_result else {
                continue;
            };

            let text = doc.sql(stmt);
            let Ok(result) =
                pgls_pretty_print::format_statement(FormatStatementParams::new(ast, text, &config))
            else {
                continue;
            };

            let Some(formatted) = restore_named_parameters(text, &result.formatted, ast, None)
            else {
                continue;
            };

            formatted_sql_fn_bodies.insert(parent_id, formatted);
        }
    }

    // Reconstruct the file by replacing each statement's source span with its
    // formatted output while copying the gaps between statements (whitespace and
    // standalone comments) verbatim. libpg_query drops comments from the AST, so
    // anything that lives outside a statement's range would otherwise be lost.
    let source = doc.get_document_content();
    let mut last_end = 0usize;

    // Formatting a range leaves everything outside its statements as written.
    let collapses_blank_lines = range.is_none();

    for (stmt, ast_result) in &format_candidates {
        if stmt.is_embedded() {
            continue;
        }
        let (stmt_range, text) = (stmt.range(), doc.sql(stmt));
        if stops() {
            return None;
        }

        let stmt_start = usize::from(stmt_range.start());
        let stmt_end = usize::from(stmt_range.end());

        // Preserve the standalone comments that precede this statement, with at most one
        // blank line between statements and none before the first.
        let gap = &source[last_end..stmt_start];
        if collapses_blank_lines {
            let gap = collapse_blank_lines(gap);
            formatted_output.push_str(if last_end == 0 {
                gap.trim_start()
            } else {
                &gap
            });
        } else {
            formatted_output.push_str(gap);
        }
        last_end = stmt_end;
        // The statement as written in the file, without the placeholders of the host.
        let written = &source[stmt_start..stmt_end];

        // Leave statements outside the requested range untouched.
        if range.is_some_and(|filter_range| stmt_range.intersect(filter_range).is_none()) {
            formatted_output.push_str(written);
            continue;
        }
        let unrestorable = |message: &str| {
            SDiagnostic::new(
                pgls_diagnostics::Error::from(WorkspaceError::format_error(format!(
                    "{message} could not be restored after formatting, the statement was left \
                     untouched"
                )))
                .with_file_path(path)
                .with_file_span(stmt_range),
            )
        };

        // A template placeholder that can't be read where it is, like an alias without `AS`, may
        // parse as something else, like `four $1` as a cast: the statement stays as written.
        if let Some(ambiguity) = doc.ambiguity_in(stmt_range) {
            diagnostics.push(SDiagnostic::new(
                pgls_diagnostics::Error::from(SyntaxDiagnostic::new(
                    ambiguity.message(source),
                    Some(ambiguity.placeholder),
                ))
                .with_file_path(path),
            ));
            formatted_output.push_str(written);
            continue;
        }

        match &**ast_result {
            Ok(ast) => {
                // A statement that the splitter ended at the next one stays as written, see
                // `Document::terminator`.
                let Some(terminator) = doc.terminator(stmt_range) else {
                    formatted_output.push_str(written);
                    continue;
                };
                // A statement with placeholders of the host, like a goose `ENVSUB` expansion or
                // a template directive, is printed with a tag for each placeholder, see
                // [`pgls_templating::Tagged`].
                let tagged = if doc.touches_placeholder(stmt_range) {
                    match doc
                        .preprocessed()
                        .and_then(|preprocessed| preprocessed.tag(source, stmt_range))
                        .and_then(|tagged| {
                            let converted = pgls_lexer::convert_to_positional_params(&tagged.text);
                            let ast = pgls_query::parse(&converted).ok()?.into_root()?;
                            Some((tagged, Arc::new(ast)))
                        }) {
                        Some(tagged) => Some(tagged),
                        None => {
                            diagnostics.push(unrestorable("Placeholders"));
                            formatted_output.push_str(written);
                            continue;
                        }
                    }
                } else {
                    None
                };
                let (mut ast, text) = match &tagged {
                    Some((tagged, ast)) => (Arc::clone(ast), tagged.text.as_str()),
                    None => (Arc::clone(ast), text),
                };
                if let Some(formatted_sql_fn_body) = formatted_sql_fn_bodies.get(stmt.id()) {
                    // Copies the tree only for the functions whose body is replaced.
                    sql_function::set_formatted_fn_body(
                        Arc::make_mut(&mut ast),
                        formatted_sql_fn_body,
                    );
                } else if !settings.skip_fn_bodies
                    // The body the linter reads, which isn't compiled again.
                    && let Some(body) = doc.plpgsql_body(stmt)
                {
                    // Left as written when it can't be formatted safely, see `PlpgsqlRefusal`,
                    // with an information that says why.
                    let reason = match &tagged {
                        Some(_) => Some(
                            "the statement has template placeholders, which the formatter can't \
                             place in a PL/pgSQL body yet"
                                .to_string(),
                        ),
                        None => {
                            match pgls_pretty_print::format_plpgsql_body(&ast, &body, &config) {
                                Ok(formatted) => {
                                    sql_function::set_formatted_fn_body(
                                        Arc::make_mut(&mut ast),
                                        &formatted,
                                    );
                                    None
                                }
                                Err(PlpgsqlRefusal::NotPlpgsql) => None,
                                Err(refusal) => Some(refusal.to_string()),
                            }
                        }
                    };
                    if let Some(reason) = reason {
                        diagnostics.push(SDiagnostic::new(
                            pgls_diagnostics::Error::from(PlpgsqlBodyLeftAsWritten { reason })
                                .with_file_path(path)
                                .with_file_span(stmt_range),
                        ));
                    }
                }

                match pgls_pretty_print::format_statement(FormatStatementParams {
                    terminator,
                    ..FormatStatementParams::new(&ast, text, &config)
                }) {
                    // The printer may write the directive of a template, like the `% c` of
                    // `timest % cast(...)` for `timest%amptz '...'`, also in a statement without
                    // one, which would change what the host writes.
                    Ok(result) => match restore_named_parameters(
                        text,
                        &result.formatted,
                        &ast,
                        tagged.as_ref().map(|(tagged, _)| tagged),
                    )
                    .filter(|formatted| doc.template().keeps_directives(written, formatted))
                    {
                        Some(formatted) => {
                            if written != formatted {
                                statements.push(StatementFormatResult {
                                    original: written.to_owned(),
                                    formatted: formatted.clone(),
                                    range: stmt_range,
                                });
                            }
                            formatted_output.push_str(&formatted);
                        }
                        None => {
                            diagnostics.push(unrestorable(
                                if tagged.is_some() || doc.template() != Template::None {
                                    "Placeholders"
                                } else {
                                    "Named parameters"
                                },
                            ));
                            formatted_output.push_str(written);
                        }
                    },
                    Err(err) => {
                        diagnostics.push(SDiagnostic::new(
                            pgls_diagnostics::Error::from(WorkspaceError::format_error(
                                err.to_string(),
                            ))
                            .with_file_path(path)
                            .with_file_span(stmt_range),
                        ));

                        formatted_output.push_str(written);
                    }
                }
            }
            Err(syntax_err) => {
                diagnostics.push(SDiagnostic::new(
                    pgls_diagnostics::Error::from(syntax_err.clone().span(stmt_range))
                        .with_file_path(path),
                ));

                formatted_output.push_str(written);
            }
        }
    }

    // Preserve any trailing text or comments after the last statement, without blank lines
    // at the end of the file but with its final line break.
    let rest = &source[last_end..];
    if collapses_blank_lines {
        let rest = collapse_blank_lines(rest);
        let rest = if last_end == 0 {
            rest.trim()
        } else {
            rest.trim_end()
        };
        formatted_output.push_str(rest);
        if source.ends_with('\n') && !formatted_output.is_empty() {
            formatted_output.push('\n');
        }
    } else {
        formatted_output.push_str(rest);
    }

    Some(PullFormattingResult {
        original: doc.get_document_content().to_string(),
        formatted: formatted_output,
        statements,
        diagnostics,
    })
}

/// Keeps at most one blank line in `text`, which only holds whitespace and comments. `\n` only:
/// the formatter writes its output with `\n`. The lines of a block comment stay as written, also
/// one that runs to the end of the text.
fn collapse_blank_lines(text: &str) -> String {
    let lexed = pgls_lexer::Lexer::without_copy_data(text).lex();
    let block_comments: Vec<TextRange> = lexed
        .tokens()
        .enumerate()
        .filter(|(idx, kind)| {
            *kind == pgls_lexer::SyntaxKind::COMMENT && lexed.text(*idx).starts_with("/*")
        })
        .map(|(idx, _)| lexed.range(idx))
        .collect();
    let mut result = String::with_capacity(text.len());
    // Line breaks since the last text that is not whitespace. Two make a blank line.
    let mut line_breaks = 0;
    let mut start = TextSize::from(0);
    for line in text.split_inclusive('\n') {
        let line_start = start;
        start += TextSize::of(line);
        let first = block_comments.partition_point(|comment| comment.end() <= line_start);
        if block_comments
            .get(first)
            .is_some_and(|comment| comment.start() < line_start)
        {
            result.push_str(line);
            line_breaks = usize::from(line.ends_with('\n'));
            continue;
        }
        let is_blank = line.trim().is_empty();
        let ends_line = line.ends_with('\n');
        if is_blank && ends_line {
            line_breaks += 1;
            if line_breaks <= 2 {
                result.push('\n');
            }
            continue;
        }

        result.push_str(line);
        if !is_blank {
            line_breaks = usize::from(ends_line);
        }
    }
    result
}

/// Put psql named parameters back where the formatter printed their placeholders, and then the
/// text of the file in place of the placeholders of `tagged`, see [`pgls_templating::Tagged`].
///
/// The parser only ever sees placeholders, so the printed statement carries `$1`, `':fname'` or a
/// bare identifier instead of `:id`, `:'fname'` or `:raw_data`. Substitution happens on the token
/// stream so that a `$1` inside a string literal is left alone, and the result is proven by
/// converting it back and comparing the normalized ASTs and the string placeholders, and the ASTs
/// of the text as written when that parses too: a statement that does not survive that round
/// trip is reported as unrestorable and kept as it was written.
fn restore_named_parameters(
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
