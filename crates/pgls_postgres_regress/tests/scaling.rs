//! Checks that the lexer, the splitter and the formatter take time linear in the size of their
//! input, on the regression SQL repeated and on repeats that are pathological for a hand-written
//! scanner: long runs of operator characters (#1373), deep nesting, unterminated quotes and
//! comments, and wide statements. [`LinearTime`] says how.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_pretty_print::{FormatConfig, FormatStatementParams, format_statement};
use pgls_test_utils::scaling::{CpuTime, LinearTime};

/// The most bytes of the regression SQL in one repeat.
const REGRESS_UNIT_BYTES_MAX: usize = 32 * 1024;

/// How deep the formatter's inputs nest at most: prost decodes libpg_query's parse tree to a
/// depth of 100 messages, and each level of `(a + 1)` takes two. The formatter's inputs grow in
/// width, since every repeat that nests one level deeper would hit the limit.
const FORMATTED_DEPTH_MAX: usize = 25;

#[test]
fn lexer_and_splitter_take_linear_time() {
    let regress = Workload::regress_unit();
    let workloads = [
        Workload::repeat("regression SQL", &regress, ""),
        Workload::repeat("operator run `+`", "+", ""),
        Workload::repeat("operator run `+-`", "+-", ""),
        Workload::repeat("operator run `-+`", "-+", ""),
        Workload::repeat("operator run `<>`", "<>", ""),
        Workload::repeat("`;` run", ";", ""),
        Workload::nested("parentheses", "(", "1", ")"),
        Workload::nested("block comments", "/*", "", "*/"),
        Workload::nested("brackets", "[", "1", "]"),
        Workload::repeat("unterminated string", "a; ", "'"),
        Workload::repeat("unterminated quoted name", "a; ", "\""),
        Workload::repeat("unterminated dollar quote", "a; ", "$a$"),
        Workload::repeat("unterminated block comment", "a; ", "/*"),
        Workload::repeat("string with escaped quotes", "''", ""),
        Workload::repeat("statements without `;`", "select 1 ", ""),
        Workload::repeat("named parameters", "@a :b :'c' $1 ", ""),
    ];
    for workload in &workloads {
        workload.assert_linear(Component::Lexer);
        workload.assert_linear(Component::Splitter);
    }
}

#[test]
fn formatter_takes_linear_time() {
    let workloads = [
        Workload::wide("select list", "select ", "a, ", "a"),
        Workload::wide("values rows", "values ", "(1, 'a'), ", "(1, 'a')"),
        Workload::wide("in list", "select a from t where a in (", "1, ", "1)"),
        Workload::wide(
            "and conditions",
            "select a from t where ",
            "a = 1 and ",
            "a = 1",
        ),
        Workload::wide("case branches", "select case ", "when a then 1 ", "end"),
        Workload::wide("long string", "select '", "a", "'"),
        Workload::wide("comments", "select 1 ", "-- a\n", ""),
        Workload::wide(
            "nested parentheses at the depth limit",
            "select ",
            &format!(
                "{}a{}, ",
                "(".repeat(FORMATTED_DEPTH_MAX),
                " + 1)".repeat(FORMATTED_DEPTH_MAX)
            ),
            "a",
        ),
    ];
    for workload in &workloads {
        workload.assert_linear(Component::Formatter);
    }
}

/// What a workload runs.
#[derive(Clone, Copy, Debug)]
enum Component {
    /// `Lexer::file(..).lex()` on the input.
    Lexer,
    /// `pgls_statement_splitter::split` on the input.
    Splitter,
    /// `format_statement` on the input, which is one statement.
    Formatter,
}

impl Component {
    fn run(self, sql: &str) {
        match self {
            Self::Lexer => {
                std::hint::black_box(pgls_lexer::Lexer::file(sql).lex());
            }
            Self::Splitter => {
                std::hint::black_box(pgls_statement_splitter::split(sql));
            }
            Self::Formatter => {
                let ast = pgls_query::parse(sql)
                    .ok()
                    .and_then(|parsed| parsed.into_root())
                    .unwrap_or_else(|| panic!("the formatter's input doesn't parse: {sql:.80}"));
                let config = FormatConfig::default();
                let formatted = format_statement(FormatStatementParams::new(&ast, sql, &config));
                assert!(
                    formatted.is_ok(),
                    "the formatter refuses its input: {formatted:?}\n{sql:.80}"
                );
            }
        }
    }
}

/// An input that grows with a number of repeats.
struct Workload {
    name: &'static str,
    input: Box<dyn Fn(usize) -> String>,
}

impl Workload {
    /// `unit` repeated, then `suffix`.
    fn repeat(name: &'static str, unit: &str, suffix: &str) -> Self {
        let (unit, suffix) = (unit.to_owned(), suffix.to_owned());
        Self {
            name,
            input: Box::new(move |k| unit.repeat(k) + &suffix),
        }
    }

    /// `open` repeated, `inner`, and `close` repeated as often.
    fn nested(name: &'static str, open: &str, inner: &str, close: &str) -> Self {
        let (open, inner, close) = (open.to_owned(), inner.to_owned(), close.to_owned());
        Self {
            name,
            input: Box::new(move |k| open.repeat(k) + &inner + &close.repeat(k)),
        }
    }

    /// A statement of `prefix`, `item` repeated, and `last`.
    fn wide(name: &'static str, prefix: &str, item: &str, last: &str) -> Self {
        let (prefix, item, last) = (prefix.to_owned(), item.to_owned(), last.to_owned());
        Self {
            name,
            input: Box::new(move |k| prefix.clone() + &item.repeat(k) + &last),
        }
    }

    /// The files of the latest recorded version, up to `REGRESS_UNIT_BYTES_MAX`.
    fn regress_unit() -> String {
        let version = pgls_postgres_regress::versions()
            .into_iter()
            .max_by_key(|version| version.major)
            .expect("a recorded version");
        let mut unit = String::new();
        for file in version.files() {
            if unit.len() + file.source.len() > REGRESS_UNIT_BYTES_MAX {
                continue;
            }
            unit.push_str(&file.source);
            unit.push('\n');
        }
        assert!(!unit.is_empty(), "no regression file fits");
        unit
    }

    /// Asserts that `component` takes time linear in the repeats.
    fn assert_linear(&self, component: Component) {
        LinearTime::new(
            format!("{component:?} on {}", self.name),
            &self.input,
            |sql| {
                let start = CpuTime::now();
                component.run(sql);
                start.elapsed()
            },
        )
        .assert();
    }
}
