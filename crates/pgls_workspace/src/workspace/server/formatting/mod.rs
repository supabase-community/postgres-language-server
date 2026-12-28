//! Formatting of a document. Each statement is printed on its own, and the text between the
//! statements is kept, since the parser drops comments.
//!
//! - This module goes over the document: what is printed, the text around it, and what is reported.
//! - [`printer`] prints a statement, unless it is known to be formatted.
//! - [`statement`] is the printing itself, which only depends on the text of the statement and the
//!   [`style`].

use std::sync::Arc;

use pgls_analyser::STOP_CHECK_INTERVAL;
use pgls_diagnostics::{DiagnosticExt, serde::Diagnostic as SDiagnostic};
use pgls_pretty_print::Terminator;
use pgls_query::NodeEnum;
use pgls_text_size::{TextRange, TextSize};

use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_templating::Template;

use super::document::{Document, DocumentStatement};
use crate::{
    WorkspaceError,
    diagnostics::{PlpgsqlBodyLeftAsWritten, RestOfFileLeftAsWritten},
    features::format::{PullFormattingResult, StatementFormatResult},
    settings::FormatterSettings,
};

mod named_parameters;
mod printer;
mod statement;
mod style;

use printer::StatementPrinter;
use statement::{PrintFailure, Printed};
pub(crate) use style::FormatStyle;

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

    let printer = StatementPrinter::new(doc.cache(), doc.generation(), FormatStyle::of(settings));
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
            Ok(ast) => {
                // A statement without a terminator, which the splitter ended at the next one, stays
                // as written too, see `Document::terminator`. So does one known to be formatted.
                let printed = terminator
                    .filter(|_| !as_written)
                    .and_then(|terminator| print_statement(doc, &printer, stmt, ast, terminator));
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
                match printed.text {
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
                            if doc.touches_placeholder(stmt_range)
                                || doc.template() != Template::None
                            {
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

/// Prints `stmt`, whose tree is `ast`. `None` if it is known to be formatted.
///
/// Cost: see [`StatementPrinter::print_unless_formatted`].
fn print_statement(
    doc: &Document,
    printer: &StatementPrinter<'_>,
    stmt: &DocumentStatement,
    ast: &Arc<NodeEnum>,
    terminator: Terminator,
) -> Option<Printed> {
    let source = doc.get_document_content();
    let range = stmt.range();
    let written = &source[range];
    let mut printed = if doc.touches_placeholder(range) {
        // A statement with placeholders of the host, like a goose `ENVSUB` expansion or a template
        // directive, is printed with a tag for each placeholder, see [`pgls_templating::Tagged`].
        let tagged = doc
            .preprocessed()
            .and_then(|preprocessed| preprocessed.tag(source, range));
        let input = tagged.as_ref().and_then(|tagged| {
            printer
                .input(stmt.id(), ast)
                .with_placeholders(tagged, |inner| {
                    doc.touches_placeholder(inner + range.start())
                })
        });
        match input {
            Some(input) => printer.print(input, terminator),
            None => Printed {
                text: Err(PrintFailure::Unrestorable),
                body_left_as_written: None,
            },
        }
    } else if terminator == Terminator::Semicolon && written == doc.sql(stmt) {
        printer.print_unless_formatted(stmt.id(), ast)?
    } else {
        // A statement that a meta-command ends.
        printer.print(printer.input(stmt.id(), ast), terminator)
    };
    // The printer may write the directive of a template, like the `% c` of `timest % cast(...)`
    // for `timest%amptz '...'`, also in a statement without one, which would change what the host
    // writes. A statement that prints as written keeps its directives, so this doesn't matter to
    // one known to be formatted.
    if let Ok(formatted) = &printed.text
        && !doc.template().keeps_directives(written, formatted)
    {
        printed.text = Err(PrintFailure::Unrestorable);
    }
    Some(printed)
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

#[cfg(test)]
mod tests;
