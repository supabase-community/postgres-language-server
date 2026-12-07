//! Formats one sentence per rule of Postgres' grammar (`LrParser::rule_sentences`), and one per
//! pair of a rule and a rule of a nonterminal on its right side (`LrParser::rule_pair_sentences`),
//! and checks the round trip (`FormatConfig::round_trip_failure`). The fixtures and the regression
//! statements set every field, which `field_coverage.rs` checks, but not every value of it: a
//! printer that drops `DEFAULT` from `SET STATISTICS DEFAULT` passes them. A rule like
//! `set_statistics_value: DEFAULT` is such a value, and its sentence fails the round trip. A pair
//! is a value in a place, like a qualified table in `COMMENT ON CONSTRAINT c ON s.t`, which no
//! regression statement has (#1582).
//!
//! A refusal of the printer fails the test too: it leaves a statement as written for a comment it
//! can't place or an empty string `''` the AST doesn't keep (`FormatError`), and a sentence has
//! neither, so a refused sentence is one the printer doesn't format.
//!
//! A sentence of the grammar that Postgres doesn't parse as one statement is skipped: the
//! precedences and the actions of `gram.y` reject some. Takes about a second in debug for the
//! rules and two for the pairs.

use std::panic::{AssertUnwindSafe, catch_unwind};

use pgls_pretty_print::FormatConfig;
use pgls_query::{LrParser, RuleSentence};
use rayon::prelude::*;

/// The rules and pairs whose sentences fail the round trip or are refused for a known reason, with
/// the fix in another change. A new failure fails the test; a listed one that passes is printed, to
/// be removed.
const KNOWN_FAILURES: &[(&str, &str)] = &[
    (
        "any_name: ColId attrs at 5 of CommentStmt: COMMENT ON CONSTRAINT name ON any_name IS comment_text",
        "#1582, fixed by #1591",
    ),
    (
        "any_name: ColId attrs at 5 of CommentStmt: COMMENT ON object_type_name_on_any_name name ON any_name IS comment_text",
        "#1582, fixed by #1591",
    ),
    (
        "any_operator: ColId '.' any_operator at 2 of ExclusionConstraintElem: index_elem WITH any_operator",
        "a qualified operator in EXCLUDE, the name-form audit's",
    ),
    (
        "any_operator: ColId '.' any_operator at 4 of ExclusionConstraintElem: index_elem WITH OPERATOR '(' any_operator ')'",
        "a qualified operator in EXCLUDE, the name-form audit's",
    ),
    (
        "any_name: ColId attrs at 1 of common_func_opt_item: SUPPORT any_name",
        "a qualified support function, the name-form audit's",
    ),
    (
        "a_expr: a_expr NOT_LA IN_P select_with_parens at 0 of a_expr: a_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT DOCUMENT_P at 0 of a_expr: a_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT NORMALIZED at 0 of a_expr: a_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT unicode_normal_form NORMALIZED at 0 of a_expr: a_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT json_predicate_type_constraint json_key_uniqueness_constraint_opt at 0 of a_expr: a_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr NOT_LA IN_P select_with_parens at 0 of a_expr: a_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT DOCUMENT_P at 0 of a_expr: a_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT NORMALIZED at 0 of a_expr: a_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT unicode_normal_form NORMALIZED at 0 of a_expr: a_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "a_expr: a_expr IS NOT json_predicate_type_constraint json_key_uniqueness_constraint_opt at 0 of a_expr: a_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "b_expr: b_expr IS NOT DOCUMENT_P at 0 of b_expr: b_expr IS DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
    (
        "b_expr: b_expr IS NOT DOCUMENT_P at 0 of b_expr: b_expr IS NOT DOCUMENT_P",
        "IS DOCUMENT's operand, fixed by #1599",
    ),
];

/// The least share of the sentences, in percent, that Postgres parses as one statement. About
/// 97% of the rules' and 90% of the pairs' do, the others being rejected by an action of `gram.y`;
/// fewer means the sentences or their terminals went wrong, and the test checks little.
const PARSED_PERCENT_MIN: usize = 85;

#[test]
fn a_sentence_of_every_rule_round_trips() {
    Sentences(LrParser::rule_sentences()).assert_round_trip();
}

#[test]
fn a_sentence_of_every_rule_pair_round_trips() {
    Sentences(LrParser::rule_pair_sentences()).assert_round_trip();
}

struct Sentences(Vec<RuleSentence>);

impl Sentences {
    /// Checks the round trip of each sentence that Postgres parses as one statement.
    fn assert_round_trip(self) {
        let sentences = self.0;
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
        let results = parsed
            .par_iter()
            // libpg_query adds the typed literals with a parameter, like `int $1`, for normalized
            // statements (its patch `01_parser_additional_param_ref_support`); Postgres has none,
            // so where only a constant can be, the printer's `CAST($1 AS int)` doesn't parse.
            .filter(|sentence| {
                !(sentence.rule.starts_with("AexprConst:") && sentence.rule.contains(" PARAM"))
            })
            .map(|RuleSentence { rule, sql }| {
                let failure = catch_unwind(AssertUnwindSafe(|| config.round_trip_failure(sql)))
                    .unwrap_or_else(|_| Ok(Some(format!("the printer panics\n{sql}"))));
                let failure = match failure {
                    Ok(None) => None,
                    Ok(Some(failure)) => Some(format!("{rule}\n{failure}")),
                    Err(refusal) => {
                        Some(format!("{rule}\nthe printer refuses it: {refusal}\n{sql}"))
                    }
                };
                let known = KNOWN_FAILURES.iter().find(|(known, _)| rule == known);
                (known, failure)
            })
            .collect::<Vec<_>>();
        for (known, failure) in &results {
            if let (Some((rule, reason)), None) = (known, failure) {
                eprintln!("a known failure passes, remove it: {rule} ({reason})");
            }
        }
        let failures = results
            .into_iter()
            .filter_map(|(known, failure)| failure.filter(|_| known.is_none()))
            .collect::<Vec<_>>();
        assert!(
            failures.is_empty(),
            "{} sentences fail the round trip or are refused:\n\n{}",
            failures.len(),
            failures.join("\n\n")
        );
    }
}
