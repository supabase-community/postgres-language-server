//! The formatter on any text that parses as one statement: `format_statement` doesn't panic,
//! doesn't refuse because its output doesn't parse back to the same AST, and its output formats to
//! itself (`FormatConfig::round_trip_failure`). The same oracle as the corpus test.
//!
//! Every input is also formatted as a file without a template, whole and in a range picked from
//! its bytes, and an input with a `%` or a `{` as a Go printf and a Rust fmt template, through the
//! workspace like `format` does. Each must keep its program (`TemplateFormat::changed_program`).

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use pgls_pretty_print::FormatConfig;
use pgls_templating::Template;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::testing::TemplateFormat;

/// Longer inputs mostly cost time; a statement's layout doesn't need them.
const INPUT_LEN_MAX: usize = 2000;

fuzz_target!(|data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    if sql.len() > INPUT_LEN_MAX {
        return;
    }
    if sql.contains(['%', '{']) {
        for (template, format) in [
            (Template::GoPrintf, &*GO_PRINTF),
            (Template::RustFmt, &*RUST_FMT),
        ] {
            if let Some(formatted) = format.changed_program(sql, None) {
                panic!(
                    "formatter_roundtrip: formatting the {template:?} template changed the program\n{sql}\n---\n{formatted}"
                );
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
        if let Some(formatted) = PLAIN.changed_program(sql, range) {
            panic!(
                "formatter_roundtrip: formatting the file {range:?} changed its statements\n{sql}\n---\n{formatted}"
            );
        }
    }
    let config = FormatConfig {
        line_width: 80,
        ..Default::default()
    };
    if let Some(failure) = config.round_trip_failure(sql) {
        panic!("formatter_roundtrip: {failure}");
    }
});

static GO_PRINTF: LazyLock<TemplateFormat> =
    LazyLock::new(|| TemplateFormat::new(Template::GoPrintf));
static RUST_FMT: LazyLock<TemplateFormat> =
    LazyLock::new(|| TemplateFormat::new(Template::RustFmt));
static PLAIN: LazyLock<TemplateFormat> = LazyLock::new(|| TemplateFormat::new(Template::None));
