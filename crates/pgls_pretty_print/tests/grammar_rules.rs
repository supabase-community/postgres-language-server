//! Formats one sentence per rule of Postgres' grammar (`LrParser::rule_sentences`) and checks the
//! round trip (`FormatConfig::round_trip_failure`). The fixtures and the regression statements
//! set every field, which `field_coverage.rs` checks, but not every value of it: a printer that
//! drops `DEFAULT` from `SET STATISTICS DEFAULT` passes them. A rule like
//! `set_statistics_value: DEFAULT` is such a value, and its sentence fails the round trip.
//!
//! A sentence of the grammar that Postgres doesn't parse as one statement is skipped: the
//! precedences and the actions of `gram.y` reject some. Takes about a second in debug.

use std::panic::{AssertUnwindSafe, catch_unwind};

use pgls_pretty_print::FormatConfig;
use pgls_query::{LrParser, RuleSentence};
use rayon::prelude::*;

/// The least share of the sentences, in percent, that Postgres parses as one statement. About
/// 97% do; fewer means the sentences or their terminals went wrong, and the test checks little.
const PARSED_PERCENT_MIN: usize = 90;

#[test]
fn a_sentence_of_every_rule_round_trips() {
    let sentences = LrParser::rule_sentences();
    let parsed = sentences
        .iter()
        .filter(|sentence| {
            pgls_query::parse(&sentence.sql).is_ok_and(|parsed| parsed.stmts().len() == 1)
        })
        .collect::<Vec<_>>();
    assert!(
        parsed.len() * 100 >= sentences.len() * PARSED_PERCENT_MIN,
        "only {} of {} sentences parse as one statement",
        parsed.len(),
        sentences.len()
    );

    let config = FormatConfig::default();
    let failures = parsed
        .par_iter()
        .filter_map(|RuleSentence { rule, sql }| {
            let failure = catch_unwind(AssertUnwindSafe(|| config.round_trip_failure(sql)))
                .unwrap_or_else(|_| Ok(Some(format!("the printer panics\n{sql}"))));
            match failure {
                // Another refusal leaves the statement as written, so nothing is checked.
                Ok(None) | Err(_) => None,
                Ok(Some(failure)) => Some(format!("{rule}\n{failure}")),
            }
        })
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{} rules fail the round trip:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}
