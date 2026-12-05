//! Which rules of Postgres' grammar, and which pairs of a rule and a rule of a nonterminal on its
//! right side, the regression statements of every version use (`RuleCoverage`), snapshotted with
//! the rules they don't use. The oracles that take the regression statements as their seeds can't
//! find a bug in what isn't used, like a qualified table in `COMMENT ON CONSTRAINT c ON s.t`
//! (#1582); the sentences of `LrParser::rule_sentences` and `LrParser::rule_pair_sentences` fill
//! the gaps, which the snapshot also counts.

use pgls_query::{LrParser, RuleCoverage};

#[test]
fn rules_the_regression_statements_use() {
    let mut coverage = RuleCoverage::new();
    let mut statements = 0;
    for version in pgls_postgres_regress::versions() {
        for file in version.files() {
            for statement in &file.statements {
                let sql = file.sql(statement);
                if pgls_query::parse(sql).is_ok() && coverage.add(sql) {
                    statements += 1;
                }
            }
        }
    }
    let mut report = format!(
        "{statements} regression statements use {} of {} rules and {} of {} pairs\n",
        coverage.rules().0,
        coverage.rules().1,
        coverage.pairs().0,
        coverage.pairs().1,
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
    report.push_str(&format!(
        "with the sentences of the rules and pairs that parse: {} of {} rules and {} of {} pairs\n\n\
         The rules the regression statements don't use:\n",
        coverage.rules().0,
        coverage.rules().1,
        coverage.pairs().0,
        coverage.pairs().1,
    ));
    for (lhs, rules) in unused {
        report.push_str(&format!("{lhs}: {}\n", rules.join(" | ")));
    }
    insta::assert_snapshot!("grammar_coverage", report);
}
