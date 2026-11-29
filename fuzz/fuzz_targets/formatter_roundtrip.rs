//! The formatter on any text that parses as one statement: `format_statement` doesn't panic,
//! doesn't refuse because its output doesn't parse back to the same AST, and its output formats to
//! itself (`FormatConfig::round_trip_failure`). The same oracle as the corpus test.
//!
//! An input with a `%` or a `{` is also formatted as a Go printf and a Rust fmt template, through
//! the workspace like `format` does, and must keep its program (`TemplateFormat::changed_program`).

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use pgls_pretty_print::FormatConfig;
use pgls_templating::Template;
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
            if let Some(formatted) = format.changed_program(sql) {
                panic!(
                    "formatter_roundtrip: formatting the {template:?} template changed the program\n{sql}\n---\n{formatted}"
                );
            }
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
