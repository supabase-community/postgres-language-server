//! Which rules of Postgres' grammar, and which pairs of a rule and a rule of a nonterminal on its
//! right side, the regression statements of every version use (`RuleCoverage`), snapshotted with
//! the rules they don't use. The oracles that take the regression statements as their seeds can't
//! find a bug in what isn't used, like a qualified table in `COMMENT ON CONSTRAINT c ON s.t`
//! (#1582); the sentences of `LrParser::rule_sentences` and `LrParser::rule_pair_sentences` fill
//! the gaps, which the snapshot also counts.

use std::collections::BTreeSet;

use pgls_query::{LrParser, RuleCoverage};

#[test]
fn rules_the_regression_statements_use() {
    // The distinct statements of every version: most are in all four.
    let mut texts = BTreeSet::new();
    for version in pgls_postgres_regress::versions() {
        for file in version.files() {
            for statement in &file.statements {
                texts.insert(file.sql(statement).to_owned());
            }
        }
    }
    let mut coverage = RuleCoverage::new();
    let mut statements = 0;
    for sql in &texts {
        if pgls_query::parse(sql).is_ok() && coverage.add(sql) {
            statements += 1;
        }
    }
    let ((rules, rules_total), (pairs, pairs_total)) = (coverage.rules(), coverage.pairs());
    let mut report = format!(
        "{statements} distinct regression statements use {rules} of {rules_total} rules and \
         {pairs} of {pairs_total} pairs\n",
    );
    let unused = coverage.unused_rules();
    for sentence in LrParser::rule_sentences()
        .into_iter()
        .chain(LrParser::rule_pair_sentences())
    {
        if pgls_query::parse(&sentence.sql).is_ok() {
            coverage.add(&sentence.sql);
        }
    }
    let ((rules, rules_total), (pairs, pairs_total)) = (coverage.rules(), coverage.pairs());
    report.push_str(&format!(
        "with the sentences of the rules and pairs that parse: {rules} of {rules_total} rules and \
         {pairs} of {pairs_total} pairs\n\n\
         The rules the regression statements don't use:\n",
    ));
    for (lhs, rules) in unused {
        report.push_str(&format!("{lhs}: {}\n", rules.join(" | ")));
    }
    insta::assert_snapshot!("grammar_coverage", report);
}
