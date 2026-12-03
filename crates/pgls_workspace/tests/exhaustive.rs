//! Formatting every short statement of a few alphabets ([`Texts`]) as a file of SQL, a Go printf
//! and a Rust fmt template keeps its program ([`TemplateFormat::changed_program`]), and converting
//! its named parameters keeps its length. The pull requests check the shorter statements, the
//! nightly run the longer ones.

use pgls_templating::Template;
use pgls_test_utils::exhaustive::Texts;
use pgls_workspace::testing::TemplateFormat;

/// Every statement starts with it, so that most parse.
const PREFIX: &str = "select";

/// Named parameters and what ends or continues them: names, keywords, quotes, casts, slices. The
/// parameters have names other than `a`: a placeholder with the name of an identifier of the
/// statement isn't restorable, so the formatter keeps the statement as written.
const PARAMETERS: &[&str] = &[
    " ", "a", "1", ".", "$", ":", "@", "$x", ":i", "@p", "[", "]", "as", "from", "'", "+",
];

/// Go's directives and escapes next to operators and names. The name isn't `a`, the name of the
/// placeholder of the first argument, see [`PARAMETERS`].
const GO_PRINTF: &[&str] = &[
    " ", "t", "%s", "%%", "%d", "^", "+", ".", ":", "'", "(", ")",
];

/// Rust's placeholders and escapes next to operators and names, see [`GO_PRINTF`].
const RUST_FMT: &[&str] = &[
    " ", "t", "{}", "{{", "}}", "^", "+", ".", ":", "'", "(", ")",
];

/// Each template with its alphabet and the most pieces after [`PREFIX`] that the pull requests
/// check and the nightly run checks.
const ALPHABETS: [(Template, &[&str], usize, usize); 3] = [
    (Template::None, PARAMETERS, 3, 6),
    (Template::GoPrintf, GO_PRINTF, 4, 7),
    (Template::RustFmt, RUST_FMT, 4, 7),
];

#[test]
fn every_short_statement_keeps_its_program() {
    for (template, alphabet, len_max, _) in ALPHABETS {
        check_every_statement(template, alphabet, len_max);
    }
}

#[test]
#[ignore = "takes about 10 minutes optimized; the nightly workflow runs it"]
fn every_statement_keeps_its_program() {
    for (template, alphabet, _, len_max) in ALPHABETS {
        check_every_statement(template, alphabet, len_max);
    }
}

fn check_every_statement(template: Template, alphabet: &[&str], len_max: usize) {
    let format = TemplateFormat::new(template);
    for text in Texts::new(alphabet, len_max) {
        let sql = format!("{PREFIX}{text}");
        // Panics if a placeholder doesn't keep the length of its parameter.
        pgls_lexer::convert_to_positional_params_with_metadata(&sql);
        if let Ok(Some(formatted)) = format.changed_program(&sql, None) {
            panic!("formatting {sql:?} as {template:?} changed its program: {formatted:?}");
        }
    }
}
