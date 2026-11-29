//! Checks that the lexer, the splitter and the formatter take time linear in the size of their
//! input, on the regression SQL repeated and on repeats that are pathological for a hand-written
//! scanner: long runs of operator characters (#1373), deep nesting, unterminated quotes and
//! comments, and wide statements.
//!
//! Each input is built with `n` repeats and with `SCALE * n`, where `n` is the smallest power of
//! two at which the fastest of `TIMED_RUNS` runs takes `CALIBRATED_TIME_MIN`. With linear time,
//! the larger input takes `SCALE` times as long, with quadratic `SCALE²`. The check allows
//! `RATIO_MAX`, three times the linear ratio, and takes the fastest of `TIMED_RUNS` runs, so a
//! noisy CI machine doesn't fail it, while a quadratic loop does.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::time::{Duration, Instant};

use pgls_pretty_print::{FormatConfig, FormatStatementParams, format_statement};

/// How many times larger the second input is.
const SCALE: usize = 8;

/// The most the second input may take, as a multiple of the first.
const RATIO_MAX: f64 = 3.0 * SCALE as f64;

/// How long a run of the first input takes at least, so that the timer and the noise don't
/// dominate.
const CALIBRATED_TIME_MIN: Duration = Duration::from_millis(3);

/// The most repeats the calibration tries; an input this large is linear in any case.
const REPEATS_MAX: usize = 1 << 16;

/// How many runs of each input are timed; the fastest counts.
const TIMED_RUNS: usize = 3;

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
    /// `pgls_lexer::lex` on the input.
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
                std::hint::black_box(pgls_lexer::lex(sql));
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

    /// The fastest of `runs` runs on `sql`.
    fn time(self, sql: &str, runs: usize) -> Duration {
        (0..runs)
            .map(|_| {
                let start = Instant::now();
                self.run(sql);
                start.elapsed()
            })
            .min()
            .unwrap_or_default()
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

    /// Asserts that `component` takes at most `RATIO_MAX` times as long on `SCALE` times the
    /// repeats.
    fn assert_linear(&self, component: Component) {
        // The fastest of the timed runs calibrates: a single slow run would stop at an input so
        // small that the overhead and the noise dominate.
        let mut repeats = 1;
        let mut small = component.time(&(self.input)(repeats), TIMED_RUNS);
        while repeats < REPEATS_MAX && small < CALIBRATED_TIME_MIN {
            repeats *= 2;
            small = component.time(&(self.input)(repeats), TIMED_RUNS);
        }
        let large = component.time(&(self.input)(repeats * SCALE), TIMED_RUNS);
        let ratio = large.as_secs_f64() / small.as_secs_f64().max(f64::EPSILON);
        assert!(
            ratio <= RATIO_MAX,
            "{component:?} on {}: {SCALE} times the input ({repeats} repeats) takes {ratio:.1} \
             times as long ({small:?} → {large:?}), at most {RATIO_MAX} is linear",
            self.name
        );
    }
}

