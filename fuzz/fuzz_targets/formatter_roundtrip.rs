//! The formatter on any text that parses as one statement: `format_statement` doesn't panic,
//! doesn't refuse because its output doesn't parse back to the same AST, and its output formats to
//! itself, and so does the PL/pgSQL body of a function or `DO` block
//! (`FormatConfig::round_trip_failure`). The same oracle as the corpus test.
//!
//! Every input is also formatted as a file without a template, whole and in a range picked from
//! its bytes, and an input with a `%` or a `{` as a Go printf and a Rust fmt template, through the
//! workspace like `format` does. Each must keep its program (`TemplateFormat::changed_program`).
//!
//! The inputs that an oracle skips are counted (`Skips`).

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use pgls_fuzz::{Skip, Skips};
use pgls_pretty_print::{FormatConfig, FormatError};
use pgls_templating::Template;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::testing::{TemplateFormat, UncheckedProgram};

/// Longer inputs mostly cost time; a statement's layout doesn't need them.
const INPUT_LEN_MAX: usize = 2000;

static RENDER_ERROR: Skip = Skip::new("the formatter can't render the statement");
static UNPLACEABLE_COMMENT: Skip = Skip::new("the formatter can't place a comment");
static COMMENT_LAYOUT_CYCLE: Skip = Skip::new("the formatter's comment layout doesn't stabilize");
static LOST_EMPTY_STRING: Skip = Skip::new("the AST doesn't keep an empty string of the statement");
static SPLITTER_CUT: Skip =
    Skip::new("file or template: the splitter cuts the rendered text where Postgres doesn't");
static UNREADABLE_PLACEHOLDER: Skip =
    Skip::new("template: the analysis can't read a placeholder (#1425)");
static PARAMETER_AFTER_DOLLAR: Skip =
    Skip::new("file or template: a parameter right after `$` may start a dollar quote");
static SKIPS: Skips = Skips::new(
    "formatter_roundtrip",
    &[
        &RENDER_ERROR,
        &UNPLACEABLE_COMMENT,
        &COMMENT_LAYOUT_CYCLE,
        &LOST_EMPTY_STRING,
        &SPLITTER_CUT,
        &UNREADABLE_PLACEHOLDER,
        &PARAMETER_AFTER_DOLLAR,
    ],
);

fuzz_target!(init: SKIPS.print_at_exit(), |data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    if sql.len() > INPUT_LEN_MAX {
        return;
    }
    let skip = |unchecked| match unchecked {
        UncheckedProgram::SplitterCut => SPLITTER_CUT.count(),
        UncheckedProgram::UnreadablePlaceholder => UNREADABLE_PLACEHOLDER.count(),
        UncheckedProgram::ParameterAfterDollar => PARAMETER_AFTER_DOLLAR.count(),
    };
    if sql.contains(['%', '{']) {
        for (template, format) in [
            (Template::GoPrintf, &*GO_PRINTF),
            (Template::RustFmt, &*RUST_FMT),
        ] {
            match format.changed_program(sql, None) {
                Ok(None) => {}
                Ok(Some(formatted)) => panic!(
                    "formatter_roundtrip: formatting the {template:?} template changed the program\n{sql}\n---\n{formatted}"
                ),
                Err(unchecked) => skip(unchecked),
            }
        }
    }
    // Any range, from the bytes of the input, at character boundaries.
    let hash = sql.bytes().fold(0u64, |hash, byte| {
        hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte)
    });
    let start = sql.floor_char_boundary((hash % (sql.len() as u64 + 1)) as usize);
    let len = ((hash >> 32) % ((sql.len() - start) as u64 + 1)) as usize;
    let end = sql.floor_char_boundary(start + len);
    let range = TextRange::new(TextSize::new(start as u32), TextSize::new(end as u32));
    for range in [None, Some(range)] {
        match PLAIN.changed_program(sql, range) {
            Ok(None) => {}
            Ok(Some(formatted)) => panic!(
                "formatter_roundtrip: formatting the file {range:?} changed its statements\n{sql}\n---\n{formatted}"
            ),
            // The range is checked for the same reasons as the whole file.
            Err(unchecked) => {
                skip(unchecked);
                break;
            }
        }
    }
    let config = FormatConfig {
        line_width: 80,
        ..Default::default()
    };
    match config.round_trip_failure(sql) {
        Ok(None) => {}
        Ok(Some(failure)) => panic!("formatter_roundtrip: {failure}"),
        Err(FormatError::RenderError { .. }) => RENDER_ERROR.count(),
        Err(FormatError::UnplaceableComment { .. }) => UNPLACEABLE_COMMENT.count(),
        Err(FormatError::NonIdempotentCommentLayout { .. }) => COMMENT_LAYOUT_CYCLE.count(),
        Err(FormatError::LostEmptyString) => LOST_EMPTY_STRING.count(),
        // `round_trip_failure` reports these as failures.
        Err(FormatError::ParseError { .. } | FormatError::BetaUnsupported { .. }) => {}
    }
});

static GO_PRINTF: LazyLock<TemplateFormat> =
    LazyLock::new(|| TemplateFormat::new(Template::GoPrintf));
static RUST_FMT: LazyLock<TemplateFormat> =
    LazyLock::new(|| TemplateFormat::new(Template::RustFmt));
static PLAIN: LazyLock<TemplateFormat> = LazyLock::new(|| TemplateFormat::new(Template::None));
