//! Formatting every short statement of a few alphabets ([`Texts`]) as a file of SQL, a Go printf
//! and a Rust fmt template keeps its program ([`TemplateFormat::changed_program`]), and converting
//! its named parameters keeps its length. A statement without a template that parses also
//! round-trips through the formatter ([`FormatConfig::round_trip_failure`]). The pull requests
//! check the shorter statements, the nightly run the longer ones.
//!
//! What an oracle doesn't check is counted and printed ([`Sweep::print`]): the statements that
//! don't parse, the reasons of [`UncheckedProgram`], and the formatter's refusals by kind, which
//! leave a statement as written.

use std::collections::BTreeMap;

use pgls_pretty_print::{FormatConfig, FormatError};
use pgls_templating::Template;
use pgls_test_utils::exhaustive::Texts;
use pgls_workspace::testing::{TemplateFormat, UncheckedProgram};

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

/// Comments between the items of a list and in parentheses, where the formatter must place them
/// without moving code behind a `--` (#1583). A line comment ends at its line break, so that code
/// can follow it.
const COMMENTS: &[&str] = &[
    " ", "\n", "a", "1", ",", "(", ")", "from", "--\n", "/*", "*/",
];

/// How many statements per reason [`Sweep::print`] shows, the first ones checked.
const PRINTED_EXAMPLES_MAX: usize = 3;

/// Each template with its alphabet and the most pieces after [`PREFIX`] that the pull requests
/// check and the nightly run checks.
const ALPHABETS: [(Template, &[&str], usize, usize); 4] = [
    (Template::None, PARAMETERS, 3, 6),
    (Template::GoPrintf, GO_PRINTF, 4, 7),
    (Template::RustFmt, RUST_FMT, 4, 7),
    (Template::None, COMMENTS, 4, 6),
];

#[test]
fn every_short_statement_keeps_its_program() {
    for (template, alphabet, len_max, _) in ALPHABETS {
        Sweep::new(template).check_every_statement(alphabet, len_max);
    }
}

#[test]
#[ignore = "takes about 10 minutes optimized; the nightly workflow runs it"]
fn every_statement_keeps_its_program() {
    for (template, alphabet, _, len_max) in ALPHABETS {
        Sweep::new(template).check_every_statement(alphabet, len_max);
    }
}

/// The statements of one alphabet, and what its oracles didn't check.
struct Sweep {
    template: Template,
    format: TemplateFormat,
    config: FormatConfig,
    statements: usize,
    /// The statements an oracle didn't check, by the oracle and the reason, with the first few.
    unchecked: BTreeMap<&'static str, (usize, Vec<String>)>,
}

impl Sweep {
    fn new(template: Template) -> Self {
        Self {
            template,
            format: TemplateFormat::new(template),
            config: FormatConfig {
                line_width: 80,
                ..Default::default()
            },
            statements: 0,
            unchecked: BTreeMap::new(),
        }
    }

    fn check_every_statement(mut self, alphabet: &[&str], len_max: usize) {
        for text in Texts::new(alphabet, len_max) {
            self.check(&format!("{PREFIX}{text}"));
        }
        self.print(alphabet, len_max);
    }

    fn check(&mut self, sql: &str) {
        let template = self.template;
        self.statements += 1;
        // Panics if a placeholder doesn't keep the length of its parameter.
        pgls_lexer::convert_to_positional_params_with_metadata(sql);
        match self.format.changed_program(sql, None) {
            Ok(None) => {}
            Ok(Some(formatted)) => {
                panic!("formatting {sql:?} as {template:?} changed its program: {formatted:?}")
            }
            Err(UncheckedProgram::SplitterCut) => self.count("program: the splitter cuts", sql),
            Err(UncheckedProgram::UnreadablePlaceholder) => {
                self.count("program: unreadable placeholder", sql)
            }
            Err(UncheckedProgram::ParameterAfterDollar) => {
                self.count("program: parameter after `$`", sql)
            }
        }
        // A template's text is SQL once rendered, which `changed_program` checks.
        if template != Template::None {
            return;
        }
        if pgls_query::parse(sql).is_err() {
            self.count("round trip: doesn't parse", sql);
            return;
        }
        let reason = match self.config.round_trip_failure(sql) {
            Ok(None) => return,
            Ok(Some(failure)) => panic!("formatting {sql:?}: {failure}"),
            Err(FormatError::RenderError { .. }) => "round trip: RenderError",
            Err(FormatError::UnplaceableComment { .. }) => "round trip: UnplaceableComment",
            Err(FormatError::NonIdempotentCommentLayout { .. }) => {
                "round trip: NonIdempotentCommentLayout"
            }
            Err(FormatError::LostEmptyString) => "round trip: LostEmptyString",
            // `round_trip_failure` reports these as failures.
            Err(FormatError::ParseError { .. } | FormatError::BetaUnsupported { .. }) => {
                "round trip: ParseError or BetaUnsupported"
            }
        };
        self.count(reason, sql);
    }

    fn count(&mut self, reason: &'static str, sql: &str) {
        let (count, examples) = self.unchecked.entry(reason).or_default();
        *count += 1;
        if examples.len() < PRINTED_EXAMPLES_MAX {
            examples.push(sql.to_owned());
        }
    }

    /// Prints the counts of [`Sweep::unchecked`], as the test passes.
    fn print(&self, alphabet: &[&str], len_max: usize) {
        eprintln!(
            "{:?}, {} pieces of {alphabet:?}: {} statements, unchecked:",
            self.template, len_max, self.statements
        );
        for (reason, (count, examples)) in &self.unchecked {
            eprintln!("  {count:>10}  {reason}, like {examples:?}");
        }
    }
}
