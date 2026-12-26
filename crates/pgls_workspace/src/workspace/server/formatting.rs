//! Formatting of a document. Each statement is printed on its own, and the text between the
//! statements is kept, since the parser drops comments.

use std::collections::HashSet;

use pgls_analyser::STOP_CHECK_INTERVAL;
use pgls_diagnostics::{DiagnosticExt, serde::Diagnostic as SDiagnostic};
use pgls_pretty_print::{FormatConfig, Terminator};
use pgls_text_size::{TextRange, TextSize};

use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_templating::Template;

use super::{
    document::Document,
    document_cache::FormatStyle,
    statement_printer::{self, PrintFailure, PrintInput},
};
use crate::{
    WorkspaceError,
    diagnostics::{PlpgsqlBodyLeftAsWritten, RestOfFileLeftAsWritten},
    features::format::{PullFormattingResult, StatementFormatResult},
    settings::FormatterSettings,
};

impl FormatStyle {
    /// The style of `settings`. Every setting is named, so that a new one can't be left out.
    fn of(settings: &FormatterSettings) -> Self {
        let FormatterSettings {
            // Which files are formatted.
            enabled: _,
            paths: _,
            line_width,
            indent_size,
            indent_style,
            keyword_case,
            constant_case,
            type_case,
            comma_style,
            logical_operator_placement,
            layout,
            values_row_layout,
            cast_style,
            clause_body_style,
            isolate_semicolon,
            function_argument_groups,
            skip_fn_bodies,
        } = settings;
        Self {
            config: FormatConfig {
                line_width: usize::from(*line_width),
                indent_size: usize::from(*indent_size),
                indent_style: (*indent_style).into(),
                keyword_case: (*keyword_case).into(),
                constant_case: (*constant_case).into(),
                type_case: (*type_case).into(),
                comma_style: (*comma_style).into(),
                logical_operator_placement: (*logical_operator_placement).into(),
                layout: (*layout).into(),
                values_row_layout: (*values_row_layout).into(),
                cast_style: (*cast_style).into(),
                clause_body_style: (*clause_body_style).into(),
                isolate_semicolon: *isolate_semicolon,
                function_argument_groups: function_argument_groups
                    .iter()
                    .map(|(name, size)| (name.to_lowercase(), usize::from(size.get())))
                    .collect(),
            },
            skip_fn_bodies: *skip_fn_bodies,
        }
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
    // A file over `files.maxSize` has no statements, so none of its text is known to be outside of
    // one.
    if let Some(too_large) = doc.too_large_diagnostic() {
        let content = doc.get_document_content().to_string();
        return Some(PullFormattingResult {
            original: content.clone(),
            formatted: content,
            statements: Vec::new(),
            diagnostics: vec![too_large.clone()],
        });
    }

    let style = doc.cache().format_style(FormatStyle::of(settings));
    let mut visited = 0usize;
    let mut stops = || {
        visited += 1;
        visited.is_multiple_of(STOP_CHECK_INTERVAL) && should_stop()
    };

    let mut diagnostics = Vec::new();
    let mut statements = Vec::new();
    let mut formatted_output = String::new();

    let mut format_candidates = Vec::new();
    for stmt in doc.statements().filter(|stmt| !stmt.is_embedded()) {
        if stops() {
            return None;
        }
        let ast_result = doc.parse(&stmt);
        format_candidates.push((stmt, ast_result));
    }

    // Reconstruct the file by replacing each statement's source span with its
    // formatted output while copying the gaps between statements (whitespace and
    // standalone comments) verbatim. libpg_query drops comments from the AST, so
    // anything that lives outside a statement's range would otherwise be lost.
    let source = doc.get_document_content();
    let mut last_end = 0usize;
    let mut gaps = Gaps {
        source,
        text: doc.text(),
        statements: doc.statement_ranges(),
        copy_data: doc.copy_data(),
        // Formatting a range leaves everything outside its statements as written.
        collapses_blank_lines: range.is_none(),
        as_written_until: 0,
        rest_as_written: None,
        copy_data_end: 0,
        ends_in_block_comment: false,
    };

    // Whether a `CREATE FUNCTION … BEGIN ATOMIC` that doesn't parse is open: the splitter cuts it at
    // the `;` in it, and its `END` alone would be printed as the `COMMIT` that it also means.
    let mut in_broken_routine = false;

    for (stmt, ast_result) in &format_candidates {
        let (stmt_range, text) = (stmt.range(), doc.sql(stmt));
        if stops() {
            return None;
        }

        let stmt_start = usize::from(stmt_range.start());
        let stmt_end = usize::from(stmt_range.end());

        // Preserve the standalone comments that precede this statement, with at most one
        // blank line between statements and none before the first.
        gaps.push(&mut formatted_output, last_end, stmt_start);
        let mut as_written = stmt_start < gaps.as_written_until;
        if in_broken_routine && is_end(text) {
            as_written = true;
            in_broken_routine = false;
        } else if ast_result.is_err() {
            in_broken_routine |= pgls_lexer::Lexer::without_copy_data(text)
                .lex()
                .end_state()
                .in_block();
        }
        let mut terminator = doc.terminator(stmt_range);
        match &**ast_result {
            Ok(ast) if reads_copy_data(ast) => {
                if text.trim_end().ends_with(';') {
                    gaps.follow_copy(stmt_range);
                } else {
                    gaps.keep_rest(stmt_range, Gaps::UNCLEAR_DATA);
                    // With a `;`, psql would read the text after it as data, instead of nothing.
                    terminator = terminator.map(|_| pgls_pretty_print::Terminator::Omitted);
                }
            }
            // It may hold the first rows.
            Err(_) if reads_copy_data_once_corrected(text) => gaps.follow_copy(stmt_range),
            _ => {}
        }
        if terminator.is_none() {
            gaps.follow_unterminated(stmt_range);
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
            Ok(_) => {
                if as_written {
                    formatted_output.push_str(written);
                    continue;
                }
                // A statement that the splitter ended at the next one stays as written, see
                // `Document::terminator`.
                let Some(terminator) = terminator else {
                    formatted_output.push_str(written);
                    continue;
                };
                let input = || PrintInput::of(doc.cache(), stmt.id(), doc.generation());
                let has_placeholders = doc.touches_placeholder(stmt_range);
                let printed = if has_placeholders {
                    // A statement with placeholders of the host, like a goose `ENVSUB` expansion
                    // or a template directive, is printed with a tag for each placeholder, see
                    // [`pgls_templating::Tagged`].
                    let tagged = doc
                        .preprocessed()
                        .and_then(|preprocessed| preprocessed.tag(source, stmt_range));
                    let input = tagged.as_ref().and_then(|tagged| {
                        input()?.with_placeholders(tagged, |range| {
                            doc.touches_placeholder(range + stmt_range.start())
                        })
                    });
                    let Some(input) = input else {
                        diagnostics.push(unrestorable("Placeholders"));
                        formatted_output.push_str(written);
                        continue;
                    };
                    Some(statement_printer::print(input, &style.style, terminator))
                } else if terminator == Terminator::Semicolon && written == text {
                    statement_printer::print_unless_formatted(
                        doc.cache(),
                        stmt.id(),
                        doc.generation(),
                        &style,
                    )
                } else {
                    // A statement that a meta-command ends.
                    input().map(|input| statement_printer::print(input, &style.style, terminator))
                };
                // The statement is formatted.
                let Some(printed) = printed else {
                    formatted_output.push_str(written);
                    continue;
                };
                if let Some(reason) = printed.body_left_as_written {
                    diagnostics.push(SDiagnostic::new(
                        pgls_diagnostics::Error::from(PlpgsqlBodyLeftAsWritten { reason })
                            .with_file_path(path)
                            .with_file_span(stmt_range),
                    ));
                }
                // The printer may write the directive of a template, like the `% c` of
                // `timest % cast(...)` for `timest%amptz '...'`, also in a statement without one,
                // which would change what the host writes. A statement that prints as written
                // keeps its directives, so this doesn't matter to one known to be formatted.
                let formatted = printed.text.and_then(|formatted| {
                    if doc.template().keeps_directives(written, &formatted) {
                        Ok(formatted)
                    } else {
                        Err(PrintFailure::Unrestorable)
                    }
                });
                match formatted {
                    Ok(formatted) => {
                        let start = TextSize::of(&formatted_output);
                        formatted_output.push_str(&formatted);
                        if written != formatted {
                            statements.push(StatementFormatResult {
                                original: written.to_owned(),
                                formatted_range: TextRange::at(start, TextSize::of(&formatted)),
                                formatted,
                                range: stmt_range,
                            });
                        }
                    }
                    Err(PrintFailure::Unrestorable) => {
                        diagnostics.push(unrestorable(
                            if has_placeholders || doc.template() != Template::None {
                                "Placeholders"
                            } else {
                                "Named parameters"
                            },
                        ));
                        formatted_output.push_str(written);
                    }
                    Err(PrintFailure::Format(err)) => {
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
    let rest_start = formatted_output.len();
    gaps.push(&mut formatted_output, last_end, source.len());
    if gaps.trims_end() {
        let rest = formatted_output.get(rest_start..).unwrap_or_default();
        let end = rest_start + rest.trim_end().len();
        formatted_output.truncate(end.max(gaps.copy_data_end));
        // A statement up to the end, with a quote that nothing closes, has it already.
        if source.ends_with('\n') && last_end < source.len() && !formatted_output.is_empty() {
            formatted_output.push('\n');
        }
    }

    // Nothing to say if the COPY ends the file.
    if let Some((copy, reason)) = gaps.rest_as_written
        && source
            .get(usize::from(copy.end())..)
            .is_some_and(|rest| !rest.trim().is_empty())
    {
        diagnostics.push(SDiagnostic::new(
            pgls_diagnostics::Error::from(RestOfFileLeftAsWritten {
                reason: reason.to_string(),
            })
            .with_file_path(path)
            .with_file_span(copy),
        ));
    }

    Some(PullFormattingResult {
        original: doc.get_document_content().to_string(),
        formatted: formatted_output,
        statements,
        diagnostics,
    })
}

/// Whether psql reads the data of the statement from the lines after it: `COPY … FROM STDIN`, whose
/// tree is that of `COPY … FROM STDOUT` too.
fn reads_copy_data(ast: &pgls_query::NodeEnum) -> bool {
    matches!(
        ast,
        pgls_query::NodeEnum::CopyStmt(copy)
            if copy.is_from && !copy.is_program && copy.filename.is_empty()
    )
}

fn is_end(statement: &str) -> bool {
    let word = statement.trim_end().trim_end_matches(';').trim_end();
    word.eq_ignore_ascii_case("end")
}

/// Whether a statement that doesn't parse starts with or ends in a `COPY … FROM STDIN`, e.g. one with
/// a typo in its options, one without a `;` before the next statement, or one after a statement
/// without a `;` or with an open parenthesis. The server refuses it, but the lines after it are
/// data: psql 18.6 skips them up to the `\.`, and they are read as soon as it's corrected.
///
/// Cost: a lex of the statement, and of its text from the first and from the last `COPY` on.
fn reads_copy_data_once_corrected(statement: &str) -> bool {
    use pgls_lexer::{Lexer, SyntaxKind};

    let lexed = Lexer::without_copy_data(statement).lex();
    let copies: Vec<_> = lexed
        .tokens()
        .enumerate()
        .filter(|(_, kind)| *kind == SyntaxKind::COPY_KW)
        .filter_map(|(idx, _)| statement.get(usize::from(lexed.range(idx).start())..))
        .collect();
    [copies.first(), copies.last()]
        .into_iter()
        .flatten()
        .any(|copy| {
            let with_data = format!("{copy}\n\\.");
            Lexer::file(&with_data).lex().copy_data().next().is_some()
        })
}

/// Writes the text between the statements of a file: whitespace, comments, psql meta-commands and
/// COPY data. Only the blank lines between them change.
struct Gaps<'a> {
    /// The file.
    source: &'a str,
    /// The text that its statements are read from, as long as `source`, see [`Document::text`].
    text: &'a str,
    /// The top-level statements of the file, in file order.
    statements: &'a [TextRange],
    /// The COPY data of the file, in file order.
    copy_data: &'a [TextRange],
    collapses_blank_lines: bool,
    /// Up to where the file stays as written, statements too. psql reads the data of a `COPY …
    /// FROM STDIN` from the line after it, so a line break in a statement between them would make
    /// the rest of the statement data. Data without a `\.` line runs to the end of the file:
    /// then this is `usize::MAX`.
    as_written_until: usize,
    /// The COPY after which the rest of the file stays as written, and why.
    rest_as_written: Option<(TextRange, &'static str)>,
    /// Where the last COPY data ends in the output.
    copy_data_end: usize,
    /// Whether the text written last ends in a block comment, which may be unterminated.
    ends_in_block_comment: bool,
}

impl Gaps<'_> {
    const NO_COPY_END: &'static str =
        "no `\\.` line ends the data of the COPY, so psql reads the rest of the file as data";
    const COPY_BEFORE_DATA: &'static str =
        "the COPY comes before the data of another one, so psql reads its data after that";
    const UNCLEAR_DATA: &'static str = "a missing `;`, or an open parenthesis, string or comment \
                                        before the data of the COPY, makes it unclear where it ends";

    /// Keeps the file as written from `copy` to its end.
    fn keep_rest(&mut self, copy: TextRange, reason: &'static str) {
        self.as_written_until = usize::MAX;
        self.rest_as_written.get_or_insert((copy, reason));
    }

    /// Keeps the text between the statement at `range` and the next one as written. No `;` ends
    /// the statement, so to Postgres the text is inside of it, also if it doesn't parse and the
    /// splitter cut it at a blank line, see [`Document::terminator`].
    ///
    /// Cost: a binary search.
    fn follow_unterminated(&mut self, range: TextRange) {
        let next = self
            .statements
            .partition_point(|other| other.start() < range.end());
        let end = self
            .statements
            .get(next)
            .map_or(usize::MAX, |next| usize::from(next.start()));
        self.as_written_until = self.as_written_until.max(end);
    }

    /// Keeps the file as written from the `COPY … FROM STDIN` at `copy` to its data, or to the end
    /// of the file if there's no `\.` after it. So does a second one, or a `\copy`, before the data of the first:
    /// psql reads its data after that of the first, where the lexer reads SQL. And so does one whose
    /// data the lexer doesn't find on the next line, though a `\.` comes: the statement before it
    /// isn't ended, or a string or comment on its line goes on after the data.
    ///
    /// Cost: a binary search, and a lex of the text up to the data, or a search, once for a `\.` in the
    /// rest of the file.
    fn follow_copy(&mut self, copy: TextRange) {
        let next = self
            .copy_data
            .partition_point(|data| data.start() < copy.end());
        match self.copy_data.get(next) {
            None if self.rest_as_written.is_some() => {}
            None => {
                let rest = self.source.get(usize::from(copy.end())..);
                let has_end = rest.is_some_and(pgls_lexer::Lexer::has_copy_end);
                self.keep_rest(
                    copy,
                    if has_end {
                        Self::UNCLEAR_DATA
                    } else {
                        Self::NO_COPY_END
                    },
                )
            }
            Some(_) if usize::from(copy.start()) < self.as_written_until => {
                self.keep_rest(copy, Self::COPY_BEFORE_DATA)
            }
            Some(data) => {
                let line = self
                    .source
                    .get(usize::from(copy.end())..usize::from(data.start()))
                    .unwrap_or_default();
                let lexed = pgls_lexer::Lexer::without_copy_data(line).lex();
                let holds_copy = lexed.tokens().enumerate().any(|(idx, kind)| {
                    kind == pgls_lexer::SyntaxKind::META_COMMAND
                        && pgls_lexer::Lexer::reads_copy_data(lexed.text(idx))
                });
                if line.trim_end_matches('\n').contains('\n') {
                    self.keep_rest(copy, Self::UNCLEAR_DATA);
                } else if holds_copy {
                    self.keep_rest(copy, Self::COPY_BEFORE_DATA);
                } else {
                    self.as_written_until = usize::from(data.start());
                }
            }
        }
    }

    /// Writes the text from `from` to `to`, which is outside the statements, with at most one
    /// blank line in a row, and none at the start of the file.
    ///
    /// Cost: one lex of the text without the COPY data in it.
    fn push(&mut self, output: &mut String, from: usize, to: usize) {
        debug_assert!(from <= to && to <= self.source.len());
        debug_assert_eq!(self.source.len(), self.text.len());
        let mut at = self.as_written_until.clamp(from, to);
        output.push_str(&self.source[from..at]);
        if self.collapses_blank_lines && at == 0 {
            let gap = &self.source[..to];
            at = gap.len() - gap.trim_start().len();
        }
        let first = self
            .copy_data
            .partition_point(|data| usize::from(data.start()) < at);
        for data in self.copy_data.get(first..).unwrap_or_default() {
            let (start, end) = (usize::from(data.start()), usize::from(data.end()));
            if start >= to {
                break;
            }
            debug_assert!(end <= to, "COPY data in a statement");
            self.push_text(output, at, start);
            output.push_str(&self.source[start..end]);
            at = end;
            // Postgres refuses the data if the line break after `\.` isn't that of the rows.
            if self.source[end..to].starts_with("\r\n") {
                output.push('\r');
                at += 1;
            }
            self.copy_data_end = output.len();
        }
        self.push_text(output, at, to);
    }

    /// Writes the text from `from` to `to`, which holds only whitespace, comments and
    /// meta-commands, and COPY data only if no `\.` ends it. `\n` only: the formatter writes its
    /// output with `\n`. The lines of a block comment stay as written, also one that runs to the
    /// end of the text.
    fn push_text(&mut self, output: &mut String, from: usize, to: usize) {
        let lexed = pgls_lexer::Lexer::without_copy_data(&self.text[from..to]).lex();
        let mut block_comments = Vec::new();
        let mut end = to;
        for (idx, kind) in lexed.tokens().enumerate() {
            let text = lexed.text(idx);
            if kind == pgls_lexer::SyntaxKind::COMMENT && text.starts_with("/*") {
                block_comments.push(lexed.range(idx));
            } else if kind == pgls_lexer::SyntaxKind::META_COMMAND
                && !self.has_copy_data_at(to)
                && pgls_lexer::Lexer::reads_copy_data(text)
            {
                // The rest of the file is its data.
                let copy = lexed.range(idx);
                end = from + usize::from(copy.end());
                // `from` is an offset in the file, whose length fits.
                if let Ok(from) = TextSize::try_from(from) {
                    self.keep_rest(copy + from, Self::NO_COPY_END);
                }
                break;
            }
        }
        self.ends_in_block_comment = block_comments
            .last()
            .is_some_and(|comment| usize::from(comment.end()) == to - from);
        let text = &self.source[from..end];
        if self.collapses_blank_lines {
            output.push_str(&collapse_blank_lines(text, &block_comments));
        } else {
            output.push_str(text);
        }
        output.push_str(&self.source[end..to]);
    }

    fn has_copy_data_at(&self, offset: usize) -> bool {
        self.copy_data
            .binary_search_by_key(&offset, |data| usize::from(data.start()))
            .is_ok()
    }

    /// Whether the blank lines at the end of the file are only that, once its end is written.
    fn trims_end(&self) -> bool {
        self.collapses_blank_lines
            && self.as_written_until <= self.source.len()
            && !self.ends_in_block_comment
    }
}

/// Keeps at most one blank line in `text`, except in `block_comments`, which are in order.
fn collapse_blank_lines(text: &str, block_comments: &[TextRange]) -> String {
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

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::LazyLock};

    use pgls_configuration::PartialConfiguration;
    use pgls_fs::PgLSPath;
    use proptest::prelude::*;

    use super::*;
    use crate::{
        Workspace,
        features::format::PullFileFormattingParams,
        workspace::{
            ChangeFileParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
            UpdateSettingsParams, server::WorkspaceServer,
        },
    };

    /// A workspace with one open file.
    struct OpenFile {
        workspace: WorkspaceServer,
        project_key: ProjectKey,
        path: PgLSPath,
        version: i32,
    }

    impl OpenFile {
        fn new(settings: &str, content: &str) -> Self {
            let workspace = WorkspaceServer::new();
            let project_key = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .unwrap();
            let file = Self {
                workspace,
                project_key,
                path: PgLSPath::new("test.sql"),
                version: 1,
            };
            file.configure(settings);
            file.workspace
                .open_file(OpenFileParams {
                    project_key,
                    path: file.path.clone(),
                    content: content.to_string(),
                    version: 1,
                })
                .unwrap();
            file
        }

        /// Replaces the settings with `settings`, the members of the configuration.
        fn configure(&self, settings: &str) {
            let configuration: PartialConfiguration = serde_json::from_str(&format!(
                r#"{{ "db": {{ "disableConnection": true }}, {settings} }}"#
            ))
            .unwrap();
            self.workspace
                .update_settings(UpdateSettingsParams {
                    project_key: self.project_key,
                    configuration,
                    gitignore_matches: vec![],
                    vcs_base_path: None,
                    workspace_directory: None,
                    replace: true,
                })
                .unwrap();
        }

        fn change(&mut self, content: &str) {
            self.version += 1;
            self.workspace
                .change_file(ChangeFileParams {
                    project_key: self.project_key,
                    path: self.path.clone(),
                    content: content.to_string(),
                    version: self.version,
                })
                .unwrap();
        }

        fn format(&self, range: Option<TextRange>) -> PullFormattingResult {
            self.workspace
                .pull_file_formatting(PullFileFormattingParams {
                    generation: None,
                    project_key: self.project_key,
                    path: self.path.clone(),
                    range,
                })
                .unwrap()
        }

        /// How many statements were printed since the file was opened.
        fn printed(&self) -> u64 {
            self.workspace
                .document(&self.path)
                .unwrap()
                .cache()
                .printed_statements()
        }
    }

    const DEFAULT: &str = r#""format": { "enabled": true }"#;

    #[test]
    fn only_statements_that_are_not_known_to_be_formatted_are_printed() {
        let content = "select 1;\n\ncreate table t (a int);\n\nselect 2;\n";
        let mut file = OpenFile::new(DEFAULT, content);
        assert_eq!(file.format(None).formatted, content);
        assert_eq!(file.printed(), 3);
        file.format(None);
        assert_eq!(file.printed(), 3);

        // An edit prints the statement it changed, until it is saved formatted.
        file.change(&content.replace("select 2", "SELECT  3"));
        let formatted = file.format(None).formatted;
        assert_eq!(formatted, content.replace("select 2", "select 3"));
        assert_eq!(file.printed(), 4);
        file.change(&formatted);
        assert_eq!(file.format(None).formatted, formatted);
        assert_eq!(file.printed(), 5);
        file.format(None);
        assert_eq!(file.printed(), 5);

        // Other settings than those of the formatter keep what is known, the formatter's don't,
        // also when they change back.
        file.configure(&format!(r#"{DEFAULT}, "linter": {{ "enabled": false }}"#));
        file.format(None);
        assert_eq!(file.printed(), 5);
        file.configure(r#""format": { "enabled": true, "keywordCase": "upper" }"#);
        assert!(file.format(None).formatted.starts_with("SELECT 1;"));
        assert_eq!(file.printed(), 8);
        file.configure(DEFAULT);
        assert_eq!(file.format(None).formatted, formatted);
        assert_eq!(file.printed(), 11);
    }

    /// The function appears twice, and each body is formatted.
    #[test]
    fn the_body_of_a_repeated_function_is_formatted() {
        let function =
            "create or replace function f() returns int language sql as $$SELECT  1$$;\n";
        let once = OpenFile::new(DEFAULT, function).format(None).formatted;
        assert!(once.contains("select 1"), "{once}");
        let twice = OpenFile::new(DEFAULT, &function.repeat(2)).format(None);
        assert_eq!(twice.formatted, once.repeat(2));
    }

    /// The information is about the file, so it is reported also when every statement is known to be
    /// formatted.
    #[test]
    fn a_rest_left_as_written_is_reported_on_every_format() {
        for content in [
            "select 1;\n\ncopy t from stdin;\n\n\n\nselect   2;\n",
            "select 1;\n\n\\copy t from stdin\n\n\n\nselect   2;\n",
        ] {
            let mut file = OpenFile::new(DEFAULT, content);
            let first = file.format(None);
            assert_eq!(first.formatted, content);
            assert_eq!(first.diagnostics.len(), 1, "{:?}", first.diagnostics);
            assert!(format!("{:?}", first.diagnostics).contains("rest of the file"));
            let printed = file.printed();
            for _ in 0..3 {
                assert_eq!(format!("{:?}", file.format(None)), format!("{first:?}"));
            }
            assert_eq!(file.printed(), printed, "every statement is known");

            // It goes with the reason, also when no statement changed.
            file.change(&format!("{content}\\.\n"));
            assert!(file.format(None).diagnostics.is_empty());
        }
    }

    const SETTINGS: &[&str] = &[
        DEFAULT,
        r#""format": { "enabled": true, "keywordCase": "upper" }"#,
        r#""format": { "enabled": true, "lineWidth": 30 }"#,
        r#""format": { "enabled": true, "skipFnBodies": true }"#,
        r#""format": { "enabled": true }, "templating": { "syntax": "go-printf" }"#,
        r#""format": { "enabled": true }, "templating": { "syntax": "rust-fmt" }"#,
        r#""format": { "enabled": true }, "migrations": { "tool": "goose" }"#,
        r#""format": { "enabled": true }, "migrations": { "tool": "dbmate" }"#,
        r#""format": { "enabled": true }, "files": { "maxSize": 200 }"#,
    ];

    /// Statements that are formatted, that aren't, that can't be, and what changes how the text
    /// around it is read. Few, so that the same text often appears twice.
    const PARTS: &[&str] = &[
        "select 1;",
        "select a, b from t where a = 1 and b = 2;",
        "SELECT  1;",
        "select 1",
        "select 1 \\gexec",
        "\\gset",
        "selct 1;",
        "select :a, @b;",
        "select %s, '%d';",
        "select {}, '{x}';",
        "select x%c;",
        "select a %s;",
        "select ${A}, '$B';",
        "select :'a'\n' - next';",
        "create function f() returns int language sql as $$SELECT  1$$;",
        "create function f()\nreturns int\nlanguage sql\nas $$select 1$$;",
        "create function f()\nreturns int\nlanguage sql\nas $$select 1; SELECT  2$$;",
        "create function f()\nreturns int\nlanguage sql\nas $$select %s$$;",
        "create function g() returns void language plpgsql as $$BEGIN perform  1; END$$;",
        "create function g()\nreturns void\nlanguage plpgsql\nas $$\nbegin\n  perform 1;\nend\n$$;",
        "create function g()\nreturns void\nlanguage plpgsql\nas $$\nbegin\n  -- why\n  perform  1;\nend\n$$;",
        "do $$ begin perfrm 1 end $$;",
        "copy t from stdin;",
        "copy t from stdin;\n1\n\n\n2\n\\.",
        "-- a comment",
        "/* a\n\n\n\ncomment */",
        "-- +goose Up",
        "-- +goose ENVSUB ON",
        "-- +goose ENVSUB OFF",
        "-- migrate:up",
        "-- migrate:down",
    ];

    /// Up to three statements in a row of the regression tests of the newest Postgres, with the text
    /// between them, like comments and COPY data, and of the `.sql` files below the folder
    /// `PGLS_FORMAT_SQL`, if set. Up to 4 KB each, so that a session stays fast.
    static CHUNKS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        const CHUNK_BYTES_MAX: usize = 4 * 1024;
        const FILE_BYTES_MAX: usize = 4 * 1024 * 1024;
        let mut texts: Vec<String> = pgls_postgres_regress::versions()
            .last()
            .unwrap()
            .upstream_files()
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        let mut folders: Vec<PathBuf> = std::env::var_os("PGLS_FORMAT_SQL")
            .map(PathBuf::from)
            .into_iter()
            .collect();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|extension| extension == "sql") {
                    texts.push(std::fs::read_to_string(path).unwrap());
                }
            }
        }
        let mut chunks = Vec::new();
        for text in texts.iter().filter(|text| text.len() <= FILE_BYTES_MAX) {
            let ranges = pgls_statement_splitter::split(text).ranges;
            for (index, first) in ranges.iter().enumerate() {
                let last = ranges.get(index + index % 3).unwrap_or(first);
                let chunk = &text[first.cover(*last)];
                if chunk.len() <= CHUNK_BYTES_MAX {
                    chunks.push(&*String::from(chunk).leak());
                }
            }
        }
        chunks
    });

    const SEPARATORS: &[&str] = &["\n", " ", "\n\n", "\n\n\n\n"];

    type Part = (&'static str, &'static str);

    #[derive(Debug, Clone)]
    enum Step {
        Replace(prop::sample::Index, Part),
        Insert(prop::sample::Index, Part),
        Remove(prop::sample::Index),
        /// Saves the formatted text.
        Save,
        Configure(String),
        /// Formats a range, which also learns what is formatted.
        FormatRange(prop::sample::Index, prop::sample::Index),
    }

    fn part() -> impl Strategy<Value = Part> {
        (
            prop_oneof![
                prop::sample::select(PARTS),
                any::<prop::sample::Index>().prop_map(|index| *index.get(&CHUNKS)),
            ],
            prop::sample::select(SEPARATORS),
        )
    }

    /// One of [`SETTINGS`], or any formatter settings for any host and migration tool.
    fn settings() -> impl Strategy<Value = String> {
        let style = (
            prop::sample::select(vec![20, 40, 80, 100, 200]),
            1..=8,
            prop::collection::vec(any::<bool>(), 12),
        );
        let hosts = (
            prop::sample::select(vec!["none", "go-printf", "rust-fmt"]),
            prop::sample::select(vec!["goose", "dbmate", "supabase"]),
        );
        let any_settings = (style, hosts).prop_map(
            |((line_width, indent_size, choices), (template, tool))| {
                let options = [
                    ("indentStyle", "\"tabs\""),
                    ("keywordCase", "\"upper\""),
                    ("constantCase", "\"upper\""),
                    ("typeCase", "\"upper\""),
                    ("commaStyle", "\"leading\""),
                    ("logicalOperatorPlacement", "\"leading\""),
                    ("layout", "\"expanded\""),
                    ("valuesRowLayout", "\"expanded\""),
                    ("castStyle", "\"operator\""),
                    ("clauseBodyStyle", "\"compact\""),
                    ("isolateSemicolon", "true"),
                    ("skipFnBodies", "true"),
                ];
                assert_eq!(options.len(), choices.len());
                let options: String = options
                    .iter()
                    .zip(choices)
                    .filter(|(_, chosen)| *chosen)
                    .map(|((name, value), _)| format!(r#", "{name}": {value}"#))
                    .collect();
                format!(
                    r#""format": {{ "enabled": true, "lineWidth": {line_width}, "indentSize": {indent_size}, "functionArgumentGroups": {{ "json_build_object": 2 }}{options} }}, "templating": {{ "syntax": "{template}" }}, "migrations": {{ "tool": "{tool}" }}"#
                )
            },
        );
        prop_oneof![
            prop::sample::select(SETTINGS).prop_map(String::from),
            any_settings,
        ]
    }

    fn step() -> impl Strategy<Value = Step> {
        let index = any::<prop::sample::Index>;
        prop_oneof![
            3 => (index(), part()).prop_map(|(at, part)| Step::Replace(at, part)),
            2 => (index(), part()).prop_map(|(at, part)| Step::Insert(at, part)),
            2 => index().prop_map(Step::Remove),
            2 => Just(Step::Save),
            2 => settings().prop_map(Step::Configure),
            1 => (index(), index()).prop_map(|(a, b)| Step::FormatRange(a, b)),
        ]
    }

    fn check(
        file: &OpenFile,
        settings: &str,
        content: &str,
        range: Option<TextRange>,
    ) -> Result<PullFormattingResult, TestCaseError> {
        let fresh = OpenFile::new(settings, content).format(range);
        // The second time, all that can be known is.
        for _ in 0..2 {
            let result = file.format(range);
            prop_assert_eq!(
                format!("{result:?}"),
                format!("{fresh:?}"),
                "{}\n{}",
                settings,
                content
            );
        }
        Ok(fresh)
    }

    proptest! {
        /// Formatting after edits, saves and settings changes returns what a fresh workspace
        /// does: the text, the changed statements and every diagnostic.
        #[test]
        fn formatting_an_edited_file_is_formatting_a_fresh_one(
            mut parts in prop::collection::vec(part(), 1..8),
            steps in prop::collection::vec(step(), 1..12),
        ) {
            let render = |parts: &[Part]| -> String {
                parts.iter().flat_map(|(text, separator)| [*text, *separator]).collect()
            };
            let mut settings = DEFAULT.to_string();
            let mut content = render(&parts);
            let mut file = OpenFile::new(&settings, &content);
            check(&file, &settings, &content, None)?;
            for step in steps {
                match step {
                    Step::Replace(at, part) if !parts.is_empty() => {
                        let at = at.index(parts.len());
                        parts[at] = part;
                        content = render(&parts);
                        file.change(&content);
                    }
                    Step::Replace(_, part) => {
                        parts.push(part);
                        content = render(&parts);
                        file.change(&content);
                    }
                    Step::Insert(at, part) => {
                        parts.insert(at.index(parts.len() + 1), part);
                        content = render(&parts);
                        file.change(&content);
                    }
                    Step::Remove(at) => {
                        if !parts.is_empty() {
                            parts.remove(at.index(parts.len()));
                        }
                        content = render(&parts);
                        file.change(&content);
                    }
                    Step::Save => {
                        content = check(&file, &settings, &content, None)?.formatted;
                        file.change(&content);
                    }
                    Step::Configure(new) => {
                        settings = new;
                        file.configure(&settings);
                    }
                    Step::FormatRange(a, b) => {
                        let offset = |index: prop::sample::Index| {
                            TextSize::try_from(index.index(content.len() + 1)).unwrap()
                        };
                        let (a, b) = (offset(a), offset(b));
                        let range = TextRange::new(a.min(b), a.max(b));
                        check(&file, &settings, &content, Some(range))?;
                    }
                }
                check(&file, &settings, &content, None)?;
            }
        }
    }
}
