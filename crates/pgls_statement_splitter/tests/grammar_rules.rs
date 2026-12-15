//! Splits one sentence per rule of Postgres' grammar and per pair of a rule and a rule of a
//! nonterminal on its right side (`LrParser::rule_sentences`, `LrParser::rule_pair_sentences`),
//! those of lists of keyword options (`LrParser::keyword_list_sentences`), the pairs of a
//! statement inside each statement that takes it (`LrParser::nested_pair_sentences`), and the
//! chains of three rules through a unit rule (`LrParser::rule_chain_sentences`), on its own
//! and with a statement after it where a `;` is missing, and compares the cuts with the parser
//! (`SplitResult::parser_difference`) and the grammar (`SplitResult::missed_cut`). The
//! regression statements don't use every rule, and the cut checks of `pgls_postgres_regress` only
//! put statements after their prefixes, not after a statement that ends in each rule. A pair in a
//! statement inside another, like `WITH a AS (SELECT) (SELECT)` in a view, is in a state of the
//! splitter that the same pair on its own isn't (#1767). So is a SELECT in parentheses where a
//! `(` can also open a list, like `EXPLAIN (TABLE a)`: the pairs only reach `select_with_parens`
//! with its shortest SELECT inside, so the sentence of each rule that is a SELECT is put there,
//! and the chains put a few rules of the SELECT there and in the other places of the pairs, like
//! `TABLE a` after CTEs in a view. The places of a statement include those of a rule that takes it
//! alone, like `COPY (...) TO` and a CTE for `PreparableStmt: SelectStmt`, and the nested pairs
//! before a `(` come again after each optional clause that can end the text before it, like
//! `SEARCH` at the end of the CTEs in `WITH a AS (SELECT) SEARCH ... (SELECT)` in a view.

use pgls_pretty_print::normalize_ast;
use pgls_query::{LrParser, NodeEnum, RuleSentence};
use pgls_statement_splitter::split;

/// The statement put after each sentence without a `;`.
const STATEMENT_AFTER: &str = "select 1";

/// The places of a query in parentheses where a `(` can also open a list, the options of
/// `EXPLAIN`, the columns of `INSERT INTO` and a CTE, in which the sentence of each rule that is a
/// SELECT is put. Not the pairs: they would triple the time of the test.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12049
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12269
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12868
const PARENTHESISED_QUERY_PLACES: [&str; 3] = ["explain", "insert into a", "with a as (select)"];

/// How many texts per finding the report shows, the shortest first.
const REPORTED_TEXTS_MAX: usize = 20;

#[test]
fn the_splitter_cuts_sentences_of_every_rule_like_the_parser() {
    let mut sentences = LrParser::rule_sentences();
    let parenthesised = sentences
        .iter()
        .filter(|RuleSentence { sql, .. }| {
            let root = pgls_query::parse(sql)
                .ok()
                .and_then(|parsed| parsed.into_root());
            matches!(root, Some(NodeEnum::SelectStmt(_)))
        })
        .flat_map(|RuleSentence { rule, sql }| {
            PARENTHESISED_QUERY_PLACES.map(|place| RuleSentence {
                rule: rule.clone(),
                sql: format!("{place} ({sql})"),
            })
        })
        .collect::<Vec<_>>();
    sentences.extend(parenthesised);
    sentences.extend(LrParser::rule_pair_sentences());
    sentences.extend(LrParser::keyword_list_sentences());
    sentences.extend(LrParser::nested_pair_sentences());
    sentences.extend(LrParser::rule_chain_sentences());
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
