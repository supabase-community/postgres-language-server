//! Splits one sentence per rule of Postgres' grammar and per pair of a rule and a rule of a
//! nonterminal on its right side (`LrParser::rule_sentences`, `LrParser::rule_pair_sentences`),
//! those of lists of keyword options (`LrParser::keyword_list_sentences`), and the pairs of a
//! statement inside each statement that takes it (`LrParser::nested_pair_sentences`), on its own
//! and with a statement after it where a `;` is missing, and compares the cuts with the parser
//! (`SplitResult::parser_difference`) and the grammar (`SplitResult::missed_cut`). The
//! regression statements don't use every rule, and the cut checks of `pgls_postgres_regress` only
//! put statements after their prefixes, not after a statement that ends in each rule. A pair in a
//! statement inside another, like `WITH a AS (SELECT) (SELECT)` in a view, is in a state of the
//! splitter that the same pair on its own isn't (#1767).

use pgls_pretty_print::normalize_ast;
use pgls_query::{LrParser, RuleSentence};
use pgls_statement_splitter::split;

/// The statement put after each sentence without a `;`.
const STATEMENT_AFTER: &str = "select 1";

/// How many texts per finding the report shows, the shortest first.
const REPORTED_TEXTS_MAX: usize = 20;

#[test]
fn the_splitter_cuts_sentences_of_every_rule_like_the_parser() {
    let mut sentences = LrParser::rule_sentences();
    sentences.extend(LrParser::rule_pair_sentences());
    sentences.extend(LrParser::keyword_list_sentences());
    sentences.extend(LrParser::nested_pair_sentences());
    let mut cut = Vec::new();
    let mut missed = Vec::new();
    for RuleSentence { rule, sql } in &sentences {
        if pgls_query::parse(sql).is_ok() {
            let split = split(sql);
            if matches!(split.parser_difference(sql, normalize_ast), Ok(Some(_)))
                && !split.has_bare_label_cut(sql)
            {
                cut.push(format!("{sql:?} ({rule})"));
            }
        }
        let sql = format!("{sql}\n{STATEMENT_AFTER}");
        let split = split(&sql);
        if matches!(split.missed_cut(&sql), Ok(Some(_))) {
            missed.push(format!("{sql:?} ({rule})"));
        } else if pgls_query::parse(&sql).is_ok()
            && matches!(split.parser_difference(&sql, normalize_ast), Ok(Some(_)))
            && !split.has_bare_label_cut(&sql)
        {
            cut.push(format!("{sql:?} ({rule})"));
        }
    }
    let shortest = |texts: &mut Vec<String>| {
        texts.sort_by_key(|text| (text.len(), text.clone()));
        texts
            .iter()
            .take(REPORTED_TEXTS_MAX)
            .map(|text| format!("  {text}\n"))
            .collect::<String>()
    };
    assert!(
        cut.is_empty() && missed.is_empty(),
        "{} sentences:\n{} texts that parse as a whole that the splitter cuts:\n{}\n\
         {} texts where the grammar forces a cut that the splitter misses:\n{}",
        sentences.len(),
        cut.len(),
        shortest(&mut cut),
        missed.len(),
        shortest(&mut missed),
    );
}
