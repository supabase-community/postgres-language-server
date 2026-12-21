//! Splits one sentence per rule of Postgres' grammar and per pair of a rule and a rule of a
//! nonterminal on its right side (`LrParser::rule_sentences`, `LrParser::rule_pair_sentences`),
//! those of lists of keyword options (`LrParser::keyword_list_sentences`), the pairs of a
//! statement inside each statement that takes it (`LrParser::nested_pair_sentences`), and the
//! chains of three rules through a unit rule or a list (`LrParser::rule_chain_sentences`), on its
//! own and with a statement after it where a `;` is missing, and compares the cuts with the parser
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
//! The sentences put a keyword only in the shortest context of its rule, never the splitter's
//! statement keywords as a name before the token that makes one a statement start, like the
//! column label in `select 1 as insert into a`, a SELECT INTO, or the column `begin` before its
//! label `atomic`: those are put in too, in the places of a name of [`NAME_PLACES`]. A COPY with
//! data goes after each `;` inside a sentence, see [`COPY_WITH_DATA`]. A sentence that ends in `*`
//! goes with a statement after it that holds back a keyword itself too, see
//! [`HELD_STATEMENT_AFTER`]. A sentence that ends in a keyword, which can be a name that ends it or
//! let the statement after it continue it, like `do` in `SELECT $1 DO`, goes with the statement
//! after it in a range the splitter recovers too, with a blank line after its first token, with one
//! before its last, and in a sentence of three tokens with both, see [`RECOVERED_BEFORE`]: the
//! piece after the blank line starts inside the sentence, which none of the other checks puts the
//! statement after, and with both, the piece between them is read as the rest of the sentence's
//! first token and leaves it open for the last. Longer sentences with both would take about 8 s
//! more. A sentence that parses and ends in a statement keyword also goes [`REPEATED`] times
//! before [`REPEATED_STATEMENT_AFTER`]: the statement keyword at the start of each copy is held
//! back after that keyword, which can be a name, so one statement goes on over the copies and uses
//! up its parses.

use std::collections::HashSet;

use pgls_pretty_print::normalize_ast;
use pgls_query::{LrParser, NodeEnum, RuleSentence};
use pgls_statement_splitter::{SplitResult, split};
use pgls_tokenizer::KeywordCategory;

/// The statement put after each sentence without a `;`.
const STATEMENT_AFTER: &str = "select 1";

/// How often a sentence that parses and ends in a statement keyword is put before
/// [`REPEATED_STATEMENT_AFTER`], like `ALTER EXTENSION x UPDATE` three times without a `;`, where
/// the splitter cut before the last `UPDATE` once the statement from the first `ALTER` was past
/// `UNFINISHED_STATEMENT_PARSES_MAX`.
const REPEATED: usize = 3;

/// The statement put after the copies of a sentence, see [`REPEATED`]. It starts with an
/// unreserved keyword that a statement keyword cut off at the end of the last copy takes as a
/// name, like the table of `UPDATE update a SET a = 1`, so that cut misses the one before it.
/// After [`STATEMENT_AFTER`], the cut off keyword would be a statement of its own, and the
/// grammar forces no cut that the splitter misses.
const REPEATED_STATEMENT_AFTER: &str = "update a set a = 1";

/// The statement put after each sentence that ends in `*`, which the splitter can read as a
/// multiplication that needs an operand, like the `*` of `DELETE FROM a *`. Unlike
/// [`STATEMENT_AFTER`], it starts with an unreserved keyword, which is held back there, and it
/// holds back one itself, the table `update` after `INTO`, so only Postgres' parser finds that it
/// starts a statement.
const HELD_STATEMENT_AFTER: &str = "insert into update values (1)";

/// A COPY with data, put after each `;` inside a sentence, like those between the statements of
/// `BEGIN ATOMIC` and of a rule's actions in parentheses. psql's statement goes on after such a
/// `;`, so the COPY starts none and its lines are SQL, which the parser rejects: only a lexer
/// that reads them as data makes the text parse, with the splitter's statements cut at it.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/fe_utils/psqlscan.l#L676-L689
const COPY_WITH_DATA: &str = " copy a from stdin;\n1\n\\.\n";

/// The text put before a sentence and the statement after it to make their range one that the
/// splitter recovers: the `select` after the operator is held back, so it's one range with the
/// sentence, which doesn't parse, and the recovery cuts it at the blank line put after the
/// sentence's first token or before its last. The splitter cuts the `select` off at the
/// sentence's first keyword, so [`SplitResult::missed_cut`] reads the sentence as before.
const RECOVERED_BEFORE: &str = "%select\n";

/// The places of a query in parentheses where a `(` can also open a list, the options of
/// `EXPLAIN`, the columns of `INSERT INTO` and a CTE, in which the sentence of each rule that is a
/// SELECT is put. Not the pairs: they would triple the time of the test.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12049
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12269
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12868
const PARENTHESISED_QUERY_PLACES: [&str; 3] = ["explain", "insert into a", "with a as (select)"];

/// The places of a name, with `{}` for it, that the splitter's statement keywords are put in,
/// each with the tokens put after the keyword there. After a column label, a table alias, a
/// column and a type name, the tokens that make it a statement start, see [`AFTER_LABEL`]: also
/// in the query of a view and of a prepared statement, where an `AS` comes before the query too.
/// After a window name of `OVER`, the same as after a column. After a column or an argument that
/// has a type, the types that make `update`, `alter` and `begin` one, see [`TYPES`], or an
/// argument's mode, see [`ARGUMENT_MODES`]. In the other places, the tokens the grammar puts
/// after the name.
const NAME_PLACES: [(&str, &[&str]); 40] = [
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17251
    ("select 1 as {}", &AFTER_LABEL),
    ("select 1 {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13810
    ("select from a as {}", &AFTER_LABEL),
    ("select from a {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12107
    ("create view a as select 1 as {}", &AFTER_LABEL),
    ("prepare a as select 1 as {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16928
    ("select {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13211
    ("select distinct {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14459
    ("select 1::{}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12377
    ("delete from a returning 1 as {}", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8576
    ("create function a({})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8507
    ("create function a({} int)", &ARGUMENT_MODES),
    ("create function a(in {})", &TYPES),
    ("create function a(out {})", &TYPES),
    ("create function a(inout {})", &TYPES),
    ("create function a(in out {})", &TYPES),
    ("create function a(variadic {})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8889
    ("create function a() returns table ({})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L3814
    ("create table a ({})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L2385
    ("alter table a add {}", &TYPES),
    ("alter table a add column {}", &TYPES),
    ("alter table a add if not exists {}", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L2425
    (
        "alter table a alter {}",
        &["type int", "set default 1", "drop not null"],
    ),
    ("alter table a alter column {}", &["type int"]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L2606
    ("alter table a drop {}", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14111
    ("select from a() as b({})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6413
    ("create type a as ({})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16387
    ("select window {} as ()", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16399
    ("select a() over {}", &AFTER_LABEL),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16445
    ("select a() over ({})", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14165
    ("select from xmltable('a' passing 'b' columns {})", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14284
    (
        "select from xmltable(xmlnamespaces('a' as {}), 'b' passing 'c' columns a int)",
        &[""],
    ),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14343
    ("select from json_table('a', 'b' columns ({}))", &TYPES),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14331
    (
        "select from json_table('a', 'b' as {} columns (a int))",
        &[""],
    ),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14423
    (
        "select from json_table('a', 'b' columns (nested 'c' as {} columns (a int)))",
        &[""],
    ),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16729
    ("select a({} => 1)", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13040
    ("with {} as (select) select", &["", "(a)"]),
    ("with a({}) as (select) select", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12316
    ("insert into a({}) select", &[""]),
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12549
    ("update a set {} = 1", &[""]),
];

/// The tokens that make a statement keyword a statement start, `INSERT INTO`, `DELETE FROM`,
/// `UPDATE [ONLY] name [SET]`, or a block, `BEGIN ATOMIC`, and none.
const AFTER_LABEL: [&str; 6] = ["into a", "from a", "only a", "a set a = 1", "atomic", ""];

/// The types after which `update`, `alter` and `begin` start a statement or a block: a name, a
/// `col_name_keyword`, one of the objects of `ALTER`, and `atomic`.
const TYPES: [&str; 4] = ["a", "int", "text", "atomic"];

/// The modes after an argument's name, before its type.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8566
const ARGUMENT_MODES: [&str; 5] = ["in", "out", "inout", "in out", "variadic"];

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
    for keyword in SplitResult::statement_keywords() {
        let keyword = keyword.description().trim_matches('"').to_ascii_lowercase();
        for (place, afters) in NAME_PLACES {
            for after in afters {
                sentences.push(RuleSentence {
                    rule: format!("{keyword} as a name"),
                    sql: place.replace("{}", format!("{keyword} {after}").trim_end()),
                });
            }
        }
    }
    // A quarter of the sentences come again, e.g. a pair that is the sentence of its rule.
    let mut seen = HashSet::new();
    sentences.retain(|RuleSentence { sql, .. }| seen.insert(sql.clone()));
    let statement_keywords: HashSet<String> = SplitResult::statement_keywords()
        .map(|keyword| keyword.description().trim_matches('"').to_ascii_lowercase())
        .collect();
    let mut cut = Vec::new();
    let mut missed = Vec::new();
    for RuleSentence { rule, sql } in &sentences {
        let parses = pgls_query::parse(sql).is_ok();
        if parses {
            let split = split(sql);
            if matches!(split.parser_difference(sql, normalize_ast), Ok(Some(_)))
                && !split.has_bare_label_cut(sql)
            {
                cut.push(format!("{sql:?} ({rule})"));
            }
        }
        for (at, _) in sql.match_indices(';') {
            let (before, after) = sql.split_at(at + 1);
            let sql = format!("{before}{COPY_WITH_DATA}{after}");
            let split = split(&sql);
            if matches!(split.parser_difference(&sql, normalize_ast), Ok(Some(_)))
                && !split.has_bare_label_cut(&sql)
            {
                cut.push(format!("{sql:?} ({rule}, COPY data after a `;`)"));
            }
        }
        if let (Some((first, rest)), Some((init, last))) =
            (sql.split_once(' '), sql.rsplit_once(' '))
            && KeywordCategory::of(&last.to_ascii_lowercase()).is_some()
        {
            for (before, after) in [(first, rest), (init, last)] {
                let sql = format!("{RECOVERED_BEFORE}{before}\n\n{after}\n{STATEMENT_AFTER}");
                if matches!(split(&sql).missed_cut(&sql), Ok(Some(_))) {
                    missed.push(format!("{sql:?} ({rule}, recovered after a blank line)"));
                }
                if first == init {
                    break;
                }
            }
            if let Some((middle, _)) = rest.rsplit_once(' ')
                && !middle.contains(' ')
            {
                let sql =
                    format!("{RECOVERED_BEFORE}{first}\n\n{middle}\n\n{last}\n{STATEMENT_AFTER}");
                if matches!(split(&sql).missed_cut(&sql), Ok(Some(_))) {
                    missed.push(format!("{sql:?} ({rule}, recovered after two blank lines)"));
                }
            }
            if parses && statement_keywords.contains(&last.to_ascii_lowercase()) {
                let sql = format!(
                    "{}{REPEATED_STATEMENT_AFTER}",
                    format!("{sql}\n").repeat(REPEATED)
                );
                if matches!(split(&sql).missed_cut(&sql), Ok(Some(_))) {
                    missed.push(format!("{sql:?} ({rule}, {REPEATED} times)"));
                }
            }
        }
        if sql.ends_with('*') {
            let sql = format!("{sql}\n{HELD_STATEMENT_AFTER}");
            if matches!(split(&sql).missed_cut(&sql), Ok(Some(_))) {
                missed.push(format!(
                    "{sql:?} ({rule}, {HELD_STATEMENT_AFTER:?} after it)"
                ));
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
