//! Parses every PL/pgSQL function and `DO` block of Postgres' regression suite of every supported
//! version like the workspace reads it (`PlpgsqlSource::parse` of `pgls_query_ext`), and checks the
//! tree, see `PlpgsqlOutcome`.
//!
//! One that Postgres accepted must parse, or fail only with an error that comes from the missing
//! catalog, which the workspace doesn't report. Any other error is a false positive of the
//! workspace's syntax diagnostic of PL/pgSQL bodies and fails the test, as does a tree that doesn't
//! fit its body anywhere. The errors on the other statements are snapshotted per version, grouped
//! by file, so a change in what libpg_query reads shows up in review.
//!
//! libpg_query's copy of the files of Postgres' PL/pgSQL regression suite
//! (`src/pl/plpgsql/src/sql`) has no recorded verdicts: there, only a tree that doesn't fit fails,
//! and the errors are snapshotted too.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use pgls_postgres_regress::{File, Verdict};
use pgls_query_ext::plpgsql_oracle::PlpgsqlOutcome;
use pgls_text_size::TextRange;

/// libpg_query's copy of the files of Postgres' PL/pgSQL regression suite.
const LIBPG_QUERY_FILES: &str = "../pgls_query/vendor/libpg_query/test/sql/plpgsql_regress";

#[test]
fn plpgsql_parses_what_postgres_accepts() {
    let mut false_positives = Vec::new();
    for version in pgls_postgres_regress::versions() {
        let mut report = Report::default();
        for file in version.files() {
            for statement in &file.statements {
                report.add(&file, statement.range, Some(&statement.verdict));
            }
        }
        false_positives.extend(
            report
                .false_positives
                .iter()
                .map(|entry| format!("{}: {entry}", version.tag)),
        );
        insta::assert_snapshot!(
            format!("plpgsql_{}", version.major),
            report.to_string(&version.tag)
        );
    }
    assert!(
        false_positives.is_empty(),
        "{} PL/pgSQL functions that Postgres accepted don't parse, or their trees don't fit:\n{}",
        false_positives.len(),
        false_positives.join("\n")
    );
}

#[test]
fn plpgsql_parses_libpg_query_regress_files() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(LIBPG_QUERY_FILES);
    let mut paths = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|x| x == "sql"))
        .collect::<Vec<_>>();
    paths.sort();
    assert!(!paths.is_empty(), "no files in {}", dir.display());
    let mut report = Report::default();
    for path in paths {
        let file = File {
            name: path.file_stem().unwrap().to_string_lossy().into_owned(),
            source: pgls_postgres_regress::preprocess(&fs::read_to_string(&path).unwrap()),
            statements: Vec::new(),
            objects: Vec::new(),
        };
        for range in pgls_postgres_regress::split(&file.source) {
            report.add(&file, range, None);
        }
    }
    assert!(
        report.false_positives.is_empty(),
        "{} PL/pgSQL functions whose trees don't fit:\n{}",
        report.false_positives.len(),
        report.false_positives.join("\n")
    );
    insta::assert_snapshot!("plpgsql_libpg_query", report.to_string("libpg_query"));
}

/// The outcomes of the PL/pgSQL functions of one version or set of files.
#[derive(Default)]
struct Report {
    /// The number of functions per verdict and outcome.
    counts: BTreeMap<(&'static str, &'static str), usize>,
    /// The functions that don't parse, per file in the order they were added.
    errors: Vec<(String, Vec<String>)>,
    /// The functions that fail the test.
    false_positives: Vec<String>,
}

impl Report {
    /// Adds the statement at `range` of `file`, if it is a PL/pgSQL function or `DO` block, with
    /// Postgres' verdict, if there is one.
    fn add(&mut self, file: &File, range: TextRange, verdict: Option<&Verdict>) {
        let Some(outcome) = PlpgsqlOutcome::of(&file.source[range]) else {
            return;
        };
        let verdict_name = match verdict {
            Some(Verdict::Accepted) => "accepted",
            Some(Verdict::Rejected(_)) => "rejected",
            Some(Verdict::Skipped) => "skipped",
            None => "unknown",
        };
        let outcome_name = match outcome {
            PlpgsqlOutcome::Parsed => "parsed",
            PlpgsqlOutcome::FailedWithoutCatalog(_) => "failed without a catalog",
            PlpgsqlOutcome::Failed(_) => "failed",
            PlpgsqlOutcome::BadTree(_) => "bad tree",
        };
        *self.counts.entry((verdict_name, outcome_name)).or_default() += 1;
        if matches!(outcome, PlpgsqlOutcome::Parsed) {
            return;
        }
        let (line, col) = file.line_col_at(range.start());
        let verdict = verdict.map_or_else(|| verdict_name.to_owned(), Verdict::to_string);
        let entry = format!("{line}:{col} {verdict}, {outcome}");
        let false_positive = match outcome {
            PlpgsqlOutcome::BadTree(_) => true,
            PlpgsqlOutcome::Failed(_) => verdict_name == "accepted",
            PlpgsqlOutcome::Parsed | PlpgsqlOutcome::FailedWithoutCatalog(_) => false,
        };
        if false_positive {
            self.false_positives
                .push(format!("{}.sql:{entry}", file.name));
        }
        match self.errors.last_mut() {
            Some((name, entries)) if *name == file.name => entries.push(entry),
            _ => self.errors.push((file.name.clone(), vec![entry])),
        }
    }

    fn to_string(&self, title: &str) -> String {
        let total: usize = self.counts.values().sum();
        let mut report = format!("{title}: {total} PL/pgSQL functions and DO blocks\n");
        for ((verdict, outcome), count) in &self.counts {
            report.push_str(&format!("  {verdict}, {outcome}: {count}\n"));
        }
        for (name, entries) in &self.errors {
            report.push_str(&format!("\n{name}.sql:\n"));
            for entry in entries {
                report.push_str(&format!("  {entry}\n"));
            }
        }
        report
    }
}
