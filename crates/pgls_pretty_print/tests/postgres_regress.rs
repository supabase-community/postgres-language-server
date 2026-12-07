//! Formats every statement of Postgres' own regression suite that parses, whether Postgres accepted
//! or rejected it, and checks that the output parses back to the same AST, that formatting the
//! output again changes nothing, and that it has no stray whitespace. Users format code before
//! they run it, so a statement the server rejects, for a missing table or a wrong type, is as much
//! the formatter's business as one it accepts.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

mod common;

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use pgls_postgres_regress::Verdict;
use pgls_pretty_print::{FormatConfig, PlpgsqlRefusal, format_statement_unchecked, normalize_ast};
use rayon::prelude::*;

const LINE_WIDTHS: [usize; 2] = [80, 100];

#[test]
fn formatting_preserves_every_statement_that_parses() {
    let files = common::regress_files();
    let results = files
        .par_iter()
        .flat_map_iter(|(major, file)| {
            file.statements
                .iter()
                // A statement Postgres rejected may be a syntax error, which there's no AST of.
                .filter(|statement| {
                    statement.verdict == Verdict::Accepted
                        || pgls_query::parse(file.sql(statement)).is_ok()
                })
                .map(move |statement| {
                    let sql = file.sql(statement);
                    round_trip(sql).map_err(|e| {
                        let (line, col) = file.line_col(statement);
                        format!(
                            "{major}/{}.sql:{line}:{col} ({}): {e}\n  {sql}",
                            file.name, statement.verdict
                        )
                    })
                })
        })
        .collect::<Vec<_>>();
    let checked = results.len();
    let failures = results
        .into_iter()
        .filter_map(Result::err)
        .collect::<Vec<_>>();
    assert!(checked > 0, "no statements to check");
    assert!(
        failures.is_empty(),
        "{} of {checked} statements don't survive formatting:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn round_trip(sql: &str) -> Result<(), String> {
    // An empty statement (a lone `;`) has nothing to format.
    let Some(ast) = pgls_query::parse(sql)
        .map_err(|e| format!("input doesn't parse: {e}"))?
        .into_root()
    else {
        return Ok(());
    };
    let mut expected = ast.clone();
    normalize_ast(&mut expected);
    for max_line_length in LINE_WIDTHS {
        let output = catch_unwind(AssertUnwindSafe(|| format(&ast, max_line_length)))
            .map_err(|_| format!("formatter panicked at width {max_line_length}"))?;
        let reparsed = pgls_query::parse(&output)
            .map_err(|e| format!("output doesn't parse at width {max_line_length}: {e}\n{output}"))?
            .into_root()
            .ok_or("output has no statement")?;
        let whitespace = common::whitespace_problems(&output);
        if !whitespace.is_empty() {
            return Err(format!(
                "stray whitespace at width {max_line_length}: {}\n{output}",
                whitespace.join(", ")
            ));
        }
        let empty_statements = common::empty_statements(&output);
        if !empty_statements.is_empty() {
            return Err(format!(
                "{} at width {max_line_length}\n{output}",
                empty_statements.join(", ")
            ));
        }
        let mut formatted = reparsed.clone();
        normalize_ast(&mut formatted);
        if formatted != expected {
            return Err(format!(
                "output has a different AST at width {max_line_length}\n{output}"
            ));
        }
        let reformatted = catch_unwind(AssertUnwindSafe(|| format(&reparsed, max_line_length)))
            .map_err(|_| {
                format!("formatter panicked on its own output at width {max_line_length}")
            })?;
        if reformatted != output {
            return Err(format!(
                "formatting is not idempotent at width {max_line_length}\n{output}\n---\n{reformatted}"
            ));
        }
    }
    Ok(())
}

fn format(ast: &pgls_query::NodeEnum, max_line_length: usize) -> String {
    let config = FormatConfig {
        line_width: max_line_length,
        ..Default::default()
    };
    format_statement_unchecked(ast, &config).expect("render")
}

/// Formats the PL/pgSQL body of every function and `DO` block that Postgres accepted. A body is
/// either formatted, which checks that it compiles to the same function, and then formats to
/// itself (`FormatConfig::plpgsql_round_trip_failure`), or left as written for a reason, which the
/// snapshot counts.
#[test]
fn plpgsql_bodies_round_trip_or_stay_as_written() {
    let files = common::regress_files();
    let results = files
        .par_iter()
        .flat_map_iter(|(major, file)| {
            file.statements
                .iter()
                .filter(|statement| statement.verdict == Verdict::Accepted)
                .filter_map(move |statement| {
                    let sql = file.sql(statement);
                    let ast = pgls_query::parse(sql).ok()?.into_root()?;
                    ast.string_body()?;
                    Some(plpgsql_round_trip(&ast, sql).map_err(|e| {
                        let (line, col) = file.line_col(statement);
                        format!("{major}/{}.sql:{line}:{col}: {e}\n  {sql}", file.name)
                    }))
                })
        })
        .collect::<Vec<_>>();
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for result in results {
        match result {
            Ok(outcome) => *outcomes.entry(outcome).or_default() += 1,
            Err(failure) => failures.push(failure),
        }
    }
    assert!(
        failures.is_empty(),
        "{} PL/pgSQL bodies don't survive formatting:\n{}",
        failures.len(),
        failures.join("\n")
    );
    let summary: String = outcomes
        .iter()
        .map(|(outcome, count)| format!("{count:>5} {outcome}\n"))
        .collect();
    insta::assert_snapshot!(summary);
}

/// Formats the body of `ast` at both widths. Returns what happened to it, `formatted` or why it
/// stays as written, which has to be the same at both widths: the width only changes the layout.
fn plpgsql_round_trip(ast: &pgls_query::NodeEnum, sql: &str) -> Result<String, String> {
    let mut outcome = None;
    for max_line_length in LINE_WIDTHS {
        let config = FormatConfig {
            line_width: max_line_length,
            ..Default::default()
        };
        let result = catch_unwind(AssertUnwindSafe(|| {
            config.plpgsql_round_trip_failure(ast, sql)
        }))
        .map_err(|_| format!("formatter panicked at width {max_line_length}"))?;
        let this = match result {
            Ok(None) => "formatted".to_string(),
            Ok(Some(failure)) => return Err(format!("at width {max_line_length}: {failure}")),
            Err(PlpgsqlRefusal::NotPlpgsql) => return Ok("not PL/pgSQL".to_string()),
            Err(refusal) => format!("left as written: {refusal}"),
        };
        if outcome.as_ref().is_some_and(|outcome| *outcome != this) {
            return Err(format!(
                "{outcome:?} at one width, {this} at {max_line_length}"
            ));
        }
        outcome = Some(this);
    }
    outcome.ok_or_else(|| "no width".to_string())
}
