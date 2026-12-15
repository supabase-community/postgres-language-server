//! The sweep over the grammar positions: the fuzzers' oracles on the variants of the statements of
//! Postgres' regression suite that put a statement or block keyword, a name that needs quotes or
//! one around the 63-byte limit in place of each name, give each name more or fewer parts (`t` as
//! `s.t` and `c.s.t`, `s.t` as `t`), and put a template directive or a parameter at each token
//! boundary (`pgls_postgres_regress::Variant`).
//!
//! The oracles live in their crates behind the `testing` features: the splitter's statements of a
//! variant that parses are the parser's (`SplitResult::parser_difference`, minus the bare-label
//! cuts that are by design), the splitter cuts a variant that doesn't parse where the grammar
//! forces a cut (`SplitResult::missed_cut`), `format_statement` doesn't refuse it for a failed round trip and its
//! output formats to itself (`FormatConfig::round_trip_failure`), and formatting a variant with a
//! template directive or a parameter as a file of its template keeps its program
//! (`TemplateFormat::changed_program`). The lexer cuts every variant into the tokens of Postgres'
//! scanner (`Lexed::scanner_difference`). The variants the lexer or the splitter doesn't compare,
//! like those with a psql variable, are counted by reason. An oracle that panics fails too.
//!
//! The regular run checks a fixed sample of the statements and takes seconds. The whole sweep is
//! ignored; the nightly workflow runs it in release with
//!
//! ```sh
//! cargo test -p pgls_cli --release --test grammar_positions -- --ignored
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use pgls_postgres_regress::Variant;
use pgls_pretty_print::FormatConfig;
use pgls_templating::Template;
use pgls_workspace::testing::TemplateFormat;

/// How many statements the regular run checks, spread evenly over the sorted statements.
const SAMPLE_STATEMENTS: usize = 30;

/// How many finds per oracle the report shows, the shortest first.
const REPORTED_FINDS_MAX: usize = 20;

/// The most threads the sweep runs on.
const THREADS_MAX: usize = 16;

#[test]
fn grammar_positions_of_a_sample() {
    Sweep::run(Some(SAMPLE_STATEMENTS));
}

#[test]
#[ignore = "takes minutes in release; the nightly workflow runs it"]
fn grammar_positions() {
    Sweep::run(None);
}

/// The oracles of a thread, and what they found.
struct Sweep {
    config: FormatConfig,
    go_printf: TemplateFormat,
    rust_fmt: TemplateFormat,
    parameters: TemplateFormat,
    variants: usize,
    /// The variants the lexer isn't compared on, by reason.
    lexer_uncompared: BTreeMap<pgls_lexer::Uncompared, usize>,
    /// The variants the splitter isn't compared on, by reason.
    splitter_uncompared: BTreeMap<pgls_statement_splitter::Uncompared, usize>,
    /// The variants that failed, by oracle.
    finds: BTreeMap<&'static str, BTreeSet<String>>,
}

impl Sweep {
    fn new() -> Self {
        Self {
            config: FormatConfig {
                line_width: 80,
                ..Default::default()
            },
            go_printf: TemplateFormat::new(Template::GoPrintf),
            rust_fmt: TemplateFormat::new(Template::RustFmt),
            parameters: TemplateFormat::new(Template::None),
            variants: 0,
            lexer_uncompared: BTreeMap::new(),
            splitter_uncompared: BTreeMap::new(),
            finds: BTreeMap::new(),
        }
    }

    /// Checks the variants of every distinct regression statement of every version that parses,
    /// or of `sample` of them, and fails with a report of the finds.
    fn run(sample: Option<usize>) {
        let started = Instant::now();
        let mut statements = BTreeSet::new();
        for version in pgls_postgres_regress::versions() {
            for file in version.files() {
                for statement in &file.statements {
                    statements.insert(file.sql(statement).to_owned());
                }
            }
        }
        let statements: Vec<String> = statements
            .into_iter()
            .filter(|sql| pgls_query::parse(sql).is_ok())
            .collect();
        let step = sample.map_or(1, |sample| (statements.len() / sample).max(1));
        let checked: Vec<&String> = statements.iter().step_by(step).collect();
        let threads = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(THREADS_MAX);
        let mut sweep = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|thread| {
                    let checked = &checked;
                    std::thread::Builder::new()
                        // libpg_query and the printer recurse with the depth of an expression.
                        .stack_size(pgls_workspace::WORKER_STACK_SIZE_BYTES)
                        .spawn_scoped(scope, move || {
                            let mut sweep = Sweep::new();
                            for sql in checked.iter().skip(thread).step_by(threads) {
                                for variant in Variant::of(sql) {
                                    sweep.check(&variant);
                                }
                            }
                            sweep
                        })
                        .expect("a thread")
                })
                .collect();
            let mut workers = workers
                .into_iter()
                .map(|worker| worker.join().expect("a sweep"));
            let mut sweep = workers.next().expect("a thread");
            for other in workers {
                sweep.variants += other.variants;
                for (uncompared, count) in other.lexer_uncompared {
                    *sweep.lexer_uncompared.entry(uncompared).or_default() += count;
                }
                for (uncompared, count) in other.splitter_uncompared {
                    *sweep.splitter_uncompared.entry(uncompared).or_default() += count;
                }
                for (oracle, finds) in other.finds {
                    sweep.finds.entry(oracle).or_default().extend(finds);
                }
            }
            sweep
        });
        eprintln!(
            "grammar positions: {} variants of {} of {} statements on {threads} threads in \
             {:.1?}; the lexer not compared on {:?}, the splitter on {:?}",
            sweep.variants,
            checked.len(),
            statements.len(),
            started.elapsed(),
            sweep.lexer_uncompared,
            sweep.splitter_uncompared,
        );
        sweep.finds.retain(|_, finds| !finds.is_empty());
        assert!(sweep.finds.is_empty(), "{}", sweep.report());
    }

    /// Runs the oracles that apply to `variant`.
    fn check(&mut self, variant: &Variant) {
        self.variants += 1;
        let sql = variant.sql.as_str();
        match catch_unwind(|| pgls_lexer::Lexer::file(sql).lex().scanner_difference()) {
            Ok(Ok(None)) => {}
            Ok(Err(uncompared)) => *self.lexer_uncompared.entry(uncompared).or_default() += 1,
            Ok(Ok(Some(_))) | Err(_) => self.find("lexer", sql),
        }
        if pgls_query::parse(sql).is_ok() {
            let split = catch_unwind(|| {
                let split = pgls_statement_splitter::split(sql);
                match split.parser_difference(sql, pgls_pretty_print::normalize_ast) {
                    Ok(Some(_)) if split.has_bare_label_cut(sql) => Ok(None),
                    difference => difference,
                }
            });
            match split {
                Ok(Ok(None)) => {}
                // Only a text other than the one split has COPY data off it.
                Ok(Err(uncompared))
                    if uncompared != pgls_statement_splitter::Uncompared::CopyDataOffText =>
                {
                    *self.splitter_uncompared.entry(uncompared).or_default() += 1;
                }
                Ok(_) | Err(_) => self.find("splitter", sql),
            }
            let config = &self.config;
            if catch_unwind(|| matches!(config.round_trip_failure(sql), Ok(Some(_))))
                .unwrap_or(true)
            {
                self.find("format", sql);
            }
        } else {
            match catch_unwind(|| pgls_statement_splitter::split(sql).missed_cut(sql)) {
                Ok(Ok(None)) => {}
                Ok(Err(uncompared)) => {
                    *self.splitter_uncompared.entry(uncompared).or_default() += 1;
                }
                Ok(Ok(Some(_))) | Err(_) => self.find("splitter cut", sql),
            }
        }
        let (oracle, format) = match variant.placeholder {
            None => return,
            Some(Template::GoPrintf) => ("go-printf template", &self.go_printf),
            Some(Template::RustFmt) => ("rust-fmt template", &self.rust_fmt),
            Some(Template::None) => ("parameters", &self.parameters),
        };
        let changed = catch_unwind(AssertUnwindSafe(|| {
            matches!(format.changed_program(sql, None), Ok(Some(_)))
        }));
        if changed.unwrap_or(true) {
            self.find(oracle, sql);
        }
    }

    fn find(&mut self, oracle: &'static str, sql: &str) {
        self.finds.entry(oracle).or_default().insert(sql.to_owned());
    }

    /// The number of finds per oracle and the shortest of them.
    fn report(&self) -> String {
        let mut report = String::from("the oracles failed on these variants:\n");
        for (oracle, finds) in &self.finds {
            report.push_str(&format!("\n{oracle}: {} variants\n", finds.len()));
            let mut shortest: Vec<&String> = finds.iter().collect();
            shortest.sort_by_key(|sql| (sql.len(), sql.as_str()));
            for sql in shortest.into_iter().take(REPORTED_FINDS_MAX) {
                report.push_str(&format!("  {sql:?}\n"));
            }
        }
        report
    }
}
