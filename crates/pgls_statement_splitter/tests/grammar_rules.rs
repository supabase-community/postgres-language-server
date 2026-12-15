//! Splits one sentence per rule of Postgres' grammar and per pair of a rule and a rule of a
//! nonterminal on its right side (`LrParser::rule_sentences`, `LrParser::rule_pair_sentences`),
//! those of lists of keyword options (`LrParser::keyword_list_sentences`), and the pairs of a
//! statement inside each statement that takes it (`LrParser::nested_pair_sentences`), on its own
//! and with a statement after it where a `;` is missing, and compares the cuts with the parser
//! (`SplitResult::parser_difference`) and the grammar (`SplitResult::missed_cut`). The
//! regression statements don't use every rule, and the cut checks of `pgls_postgres_regress` only
//! put statements after their prefixes, not after a statement that ends in each rule. A pair in a
//! statement inside another, like `WITH a AS (SELECT) (SELECT)` in a view, is in a state of the
//! splitter that the same pair on its own isn't (#1767). So is a SELECT in parentheses where a
//! `(` can also open a list, like `EXPLAIN (TABLE a)`: the pairs only reach `select_with_parens`
//! with its shortest SELECT inside, so the sentence of each rule that is a SELECT is put there.
//! The sentences put a keyword only in the shortest context of its rule, never the splitter's
//! statement keywords as a name before the token that makes one a statement start, like the
//! column label in `select 1 as insert into a`, a SELECT INTO: those are put in too.

use pgls_pretty_print::normalize_ast;
use pgls_query::{LrParser, NodeEnum, RuleSentence};
use pgls_statement_splitter::{SplitResult, split};

/// The statement put after each sentence without a `;`.
const STATEMENT_AFTER: &str = "select 1";

/// The places of a query in parentheses where a `(` can also open a list, the options of
/// `EXPLAIN`, the columns of `INSERT INTO` and a CTE, in which the sentence of each rule that is a
/// SELECT is put. Not the pairs: they would triple the time of the test.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12049
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12269
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12868
const PARENTHESISED_QUERY_PLACES: [&str; 3] = ["explain", "insert into a", "with a as (select)"];

/// The places of a name, with `{}` for it, that the splitter's statement keywords are put in: a
/// column label and a table alias, with `AS` and without, also in the query of a view and of a
/// prepared statement, where an `AS` comes before the query too.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12107
const NAME_PLACES: [&str; 6] = [
    "select 1 as {}",
    "select 1 {}",
    "select from a as {}",
    "select from a {}",
    "create view a as select 1 as {}",
    "prepare a as select 1 as {}",
];

/// The tokens put after a statement keyword in each of [`NAME_PLACES`]: those that make it a
/// statement start, `INSERT INTO`, `DELETE FROM`, `UPDATE [ONLY] name [SET]`, and none.
const AFTER_NAME: [&str; 5] = ["into a", "from a", "only a", "a set a = 1", ""];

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
    for keyword in SplitResult::statement_keywords() {
        let keyword = keyword.description().trim_matches('"').to_ascii_lowercase();
        for place in NAME_PLACES {
            for after in AFTER_NAME {
                sentences.push(RuleSentence {
                    rule: format!("{keyword} as a name"),
                    sql: format!("{} {after}", place.replace("{}", &keyword))
                        .trim_end()
                        .to_owned(),
                });
            }
        }
    }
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
