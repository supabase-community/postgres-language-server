#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_pretty_print::{
    CommaStyle, FormatConfig, FormatError, FormatStatementParams, IndentStyle, KeywordCase, Layout,
    LogicalOperatorPlacement, format_statement,
};

fn expanded_config() -> FormatConfig {
    FormatConfig {
        line_width: 200,
        indent_size: 4,
        indent_style: IndentStyle::Tabs,
        keyword_case: KeywordCase::Upper,
        layout: Layout::Expanded,
        logical_operator_placement: LogicalOperatorPlacement::Leading,
        isolate_semicolon: true,
        ..Default::default()
    }
}

fn format_idempotently(sql: &str, config: &FormatConfig) -> String {
    let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let first = format_statement(FormatStatementParams::new(&ast, sql, config))
        .unwrap()
        .formatted;

    let ast = pgls_query::parse(&first).unwrap().into_root().unwrap();
    let second = format_statement(FormatStatementParams::new(&ast, &first, config))
        .unwrap()
        .formatted;
    assert_eq!(second, first);
    first
}

fn assert_layout(sql: &str, expected: &str) {
    assert_eq!(format_idempotently(sql, &expanded_config()), expected);
}

#[test]
fn trailing_comment_keeps_the_simple_case_condition_together() {
    let output = format_idempotently(
        "SELECT CASE WHEN ecrictbimmsynd.codnatopr = 'SLD' -- automatic generated lines\n\
         THEN 'SLD' ELSE 'OTHER' END;",
        &expanded_config(),
    );
    assert!(
        output.contains("WHEN ecrictbimmsynd.codnatopr = 'SLD' -- automatic generated lines\n")
    );
    assert!(!output.contains("\n\n"));
}

#[test]
fn trailing_comment_does_not_hide_the_following_condition_in_fit_layout() {
    let output = format_idempotently(
        "SELECT * FROM t WHERE a = 1 -- first condition\nAND b = 2;",
        &FormatConfig::default(),
    );
    assert!(output.contains("a = 1 -- first condition\n"));
    assert!(output.contains("\n  and\n  b = 2;"), "{output}");
    assert!(!output.contains("\n\n"));
}

#[test]
fn standalone_comment_stays_before_a_parenthesized_operand() {
    let output = format_idempotently(
        "SELECT * FROM t WHERE a = 1\n-- grouped alternatives\nAND (b = 2 OR c = 3);",
        &expanded_config(),
    );
    assert!(output.contains("-- grouped alternatives\n\tAND ("));
}

#[test]
fn a_comment_before_the_operand_of_a_prefix_operator_keeps_its_line() {
    // Behind `-`, `--` would lex as one comment; behind `**`, the comments would move after `t`.
    for (sql, expected) in [
        ("SELECT-\n--\n_", "select\n  -\n  --\n  _;"),
        (
            "SELECT **\n-- a\n-- b\nt",
            "select\n  **\n  -- a\n  -- b\n  t;",
        ),
        ("SELECT 1 - -\n-- a\nt", "select\n  1 -\n  -\n  -- a\n  t;"),
    ] {
        assert_eq!(
            format_idempotently(sql, &FormatConfig::default()),
            expected,
            "{sql}"
        );
    }
}

#[test]
fn comment_after_the_conjunction_stays_after_the_conjunction() {
    let output = format_idempotently(
        "SELECT * FROM t WHERE a = 1 AND -- second condition\nb = 2;",
        &expanded_config(),
    );
    assert!(output.contains("AND -- second condition\n"), "{output}");
    assert!(output.contains("b = 2"));
    assert!(!output.contains("\n\n"));
}

#[test]
fn comment_after_an_opening_parenthesis_stays_with_the_next_operand() {
    for config in [FormatConfig::default(), expanded_config()] {
        let output = format_idempotently(
            "SELECT * FROM t WHERE (a >= '6000' AND a <= '6799')\n\
             OR ( -- non-numeric classes\ncoalesce(a, '') ~ '[A-Z]');",
            &config,
        )
        .to_ascii_lowercase();
        assert!(
            !output.contains("'6799' -- non-numeric classes"),
            "{output}"
        );
        let comment = output.find("-- non-numeric classes").unwrap();
        let operand = output.find("coalesce(").unwrap();
        assert!(comment < operand, "{output}");
        let between = &output[comment + "-- non-numeric classes".len()..operand];
        assert!(between.trim().is_empty(), "{output}");
    }
}

#[test]
fn trailing_comment_keeps_the_case_condition_together() {
    assert_layout(
        "SELECT CASE WHEN ecrictbimmsynd.codtyprept = 'B0'\n\
         AND planctb_tab.codplanctb < 700000 -- test\n\
         THEN 'CURRENT EXPENSES'\n\
         WHEN ecrictbimmsynd.codtyprept IS NOT NULL THEN 'REPAIR TO DO' END;",
        "SELECT\n\
         \tCASE\n\
         \t\tWHEN ecrictbimmsynd.codtyprept = 'B0'\n\
         \t\t\tAND planctb_tab.codplanctb < 700000 -- test\n\
         \t\t\tTHEN 'CURRENT EXPENSES'\n\
         \t\tWHEN ecrictbimmsynd.codtyprept IS NOT NULL\n\
         \t\t\tTHEN 'REPAIR TO DO'\n\
         \tEND\n\
         ;",
    );
}

#[test]
fn standalone_comment_stays_before_the_conjunction_it_documents() {
    for keyword in ["AND", "OR"] {
        assert_layout(
            &format!(
                "SELECT CASE WHEN ecrictbimmsynd.codnatopr = 'SLD' THEN 'SLD'\n\
                 WHEN ecrictbimmsynd.codtyprept = 'B0'\n\
                 -- 700000 is a big number\n\
                 {keyword} planctb_tab.codplanctb < 700000 THEN 'CURRENT EXPENSES' END;"
            ),
            &format!(
                "SELECT\n\
                 \tCASE\n\
                 \t\tWHEN ecrictbimmsynd.codnatopr = 'SLD'\n\
                 \t\t\tTHEN 'SLD'\n\
                 \t\tWHEN ecrictbimmsynd.codtyprept = 'B0'\n\
                 \t\t\t-- 700000 is a big number\n\
                 \t\t\t{keyword} planctb_tab.codplanctb < 700000\n\
                 \t\t\tTHEN 'CURRENT EXPENSES'\n\
                 \tEND\n\
                 ;"
            ),
        );
    }
}

fn format_both_layouts(sql: &str) -> [String; 2] {
    let expanded = FormatConfig {
        layout: Layout::Expanded,
        ..Default::default()
    };
    [
        format_idempotently(sql, &FormatConfig::default()),
        format_idempotently(sql, &expanded),
    ]
}

#[test]
fn a_comment_before_else_stays_before_else() {
    for output in
        format_both_layouts("select case when a then 'x' /* inline */ else 'y' end from t")
    {
        assert!(output.contains("'x' /* inline */"), "{output}");
    }
    for output in
        format_both_layouts("select case when a then 'x'\n-- before else\nelse 'y' end from t")
    {
        assert!(output.contains("-- before else\n"), "{output}");
        let comment = output.find("-- before else").unwrap();
        assert!(comment < output.find("else 'y'").unwrap(), "{output}");
    }
}

#[test]
fn a_comment_before_then_stays_before_then() {
    for output in format_both_layouts("select case when a /* cond */ then 1 else 2 end from t") {
        assert!(output.contains("a /* cond */"), "{output}");
        assert!(!output.contains("then /* cond */"), "{output}");
    }
}

#[test]
fn a_comment_before_end_stays_inside_the_case() {
    for output in format_both_layouts("select case when a then 1 else 2 /* last */ end from t") {
        assert!(output.contains("2 /* last */"), "{output}");
        assert!(!output.contains("/* last */ t"), "{output}");
    }
}

#[test]
fn a_comment_after_case_stays_before_the_first_when() {
    for output in format_both_layouts("select case -- why\nwhen a then 'x' else 'y' end from t") {
        let comment = output.find("-- why").unwrap();
        assert!(comment < output.find("when a").unwrap(), "{output}");
        assert!(!output.contains("'y' -- why"), "{output}");
    }
}

#[test]
fn a_comment_before_on_in_a_grant_stays_before_on() {
    assert_eq!(
        format_idempotently("grant select -- c\non t to u", &FormatConfig::default()),
        "grant select -- c\n  on table t\n  to u;"
    );
    assert_eq!(
        format_idempotently("grant select on t /* c */ to u", &FormatConfig::default()),
        "grant select on table t /* c */ to u;"
    );
    assert_eq!(
        format_idempotently("grant r1 /* c */ to u", &FormatConfig::default()),
        "grant r1 /* c */ to u;"
    );
}

fn leading_comma_config() -> FormatConfig {
    FormatConfig {
        comma_style: CommaStyle::Leading,
        ..Default::default()
    }
}

#[test]
fn a_fill_list_with_leading_commas_keeps_an_own_line_comment_before_the_comma() {
    for sql in [
        "select * from t where x in (1, 2\n-- c\n, 3)",
        "select * from t where x in (1, 2,\n-- c\n3)",
    ] {
        assert_eq!(
            format_idempotently(sql, &leading_comma_config()),
            "select\n  *\nfrom\n  t\nwhere\n  x\n  in (\n    1, 2\n    -- c\n    , 3\n  );"
        );
    }
    // The comment leads `y`, the first node of the item, not the operator the item's location
    // points to.
    assert_eq!(
        format_idempotently(
            "select * from t where x in (1, 2\n-- c\n, y + 3)",
            &leading_comma_config()
        ),
        "select\n  *\nfrom\n  t\nwhere\n  x\n  in (\n    1, 2\n    -- c\n    , y + 3\n  );"
    );
    assert_eq!(
        format_idempotently("select array[1, 2\n-- c\n, 3]", &leading_comma_config()),
        "select\n  array[\n    1, 2\n    -- c\n    , 3\n  ];"
    );
    assert_eq!(
        format_idempotently(
            "grant select on t1, t2\n-- c\n, t3 to u",
            &leading_comma_config()
        ),
        "grant select\n  on table t1, t2\n    -- c\n    , t3\n  to u;"
    );
}

#[test]
fn a_comment_before_a_comma_stays_before_the_comma() {
    for config in [FormatConfig::default(), leading_comma_config()] {
        assert_eq!(
            format_idempotently("select f(a) /* c */, b + 1 /* d */, c from t", &config),
            "select f(a) /* c */, b + 1 /* d */, c from t;"
        );
        assert_eq!(
            format_idempotently("select * from t where x in (1 /* one */, 2)", &config),
            "select * from t where x in (1 /* one */, 2);"
        );
    }
    assert_eq!(
        format_idempotently("select a /* c */, b from t", &expanded_config()),
        "SELECT\n\ta /* c */,\n\tb\nFROM\n\tt\n;"
    );
}

#[test]
fn a_comment_before_a_clause_keyword_stays_before_the_keyword() {
    for (sql, expected) in [
        ("select a /* c */ from t", "select a /* c */ from t;"),
        (
            "select a from t /* c */ where x = 1",
            "select a from t /* c */ where x = 1;",
        ),
        (
            "select a from t\n-- c\nwhere x = 1",
            "select\n  a\nfrom\n  t\n-- c\nwhere\n  x = 1;",
        ),
        (
            "select a from t where x = 1 /* c */ group by a /* d */ having count(*) > 1 /* e */ \
             order by a /* f */ limit 1 /* g */ offset 2",
            "select\n  a\nfrom\n  t\nwhere\n  x = 1 /* c */\ngroup by a /* d */\nhaving\n  \
             count(*) > 1 /* e */\norder by a /* f */\nlimit 1 /* g */\noffset 2;",
        ),
        (
            "select a from t order by a /* c */ fetch first 3 rows only",
            "select a from t order by a /* c */ limit 3;",
        ),
        (
            "select 1 /* c */ union select 2",
            "select 1 /* c */ union select 2;",
        ),
        (
            "update t /* c */ set a = 1 /* d */ from u /* e */ where t.id = u.id /* f */ returning a",
            "update t /* c */ set a = 1 /* d */ from u /* e */ where t.id = u.id /* f */ returning a;",
        ),
        (
            "delete from t /* c */ using u /* d */ where t.id = u.id",
            "delete from t /* c */ using u /* d */ where t.id = u.id;",
        ),
        (
            "merge into t /* c */ using u on t.id = u.id when matched then do nothing",
            "merge into t /* c */ using u on t.id = u.id when matched then do nothing;",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

#[test]
fn a_comment_before_a_join_keyword_stays_before_the_keyword() {
    for (sql, expected) in [
        (
            "select a from t /* c */ join u on t.id = u.id",
            "select a from t /* c */ inner join u on t.id = u.id;",
        ),
        (
            "select a from t /* c */ left join u on t.id = u.id",
            "select a from t /* c */ left outer join u on t.id = u.id;",
        ),
        (
            "select a from t join u /* c */ on t.id = u.id",
            "select a from t inner join u /* c */ on t.id = u.id;",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

#[test]
fn a_comment_before_as_stays_before_the_alias() {
    for (sql, expected) in [
        (
            "select a /* c */ as x, b from t",
            "select a /* c */ as x, b from t;",
        ),
        (
            "select f(a) /* c */ as x, b from t",
            "select f(a) /* c */ as x, b from t;",
        ),
        (
            "select a from t /* c */ as x where true",
            "select a from t /* c */ as x where true;",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

#[test]
fn a_comment_before_a_comma_stays_before_the_comma_in_every_list() {
    for config in [FormatConfig::default(), leading_comma_config()] {
        for sql in [
            "update t set a = 1 /* c */, b = 2;",
            "select sum(x) over w1 from t window w1 as (order by a) /* c */, w2 as (order by b);",
            "select f(a, b /* c */, variadic c) from t;",
            "select distinct on (a /* c */, b) a from t;",
            "alter foreign table t alter column a options (add x 'y' /* c */, add z 'w');",
        ] {
            let output = format_idempotently(sql, &config);
            assert!(output.contains("/* c */,"), "{output}");
        }
    }
    assert_eq!(
        format_idempotently(
            "create function f(a int /* c */, b int) returns int language sql as 'select 1'",
            &FormatConfig::default()
        ),
        "create function f(a int /* c */, b int)\nreturns int\nlanguage sql\nas $$select 1$$;"
    );
    assert_eq!(
        format_idempotently(
            "alter table t add column a int /* c */, add column b int",
            &FormatConfig::default()
        ),
        "alter table t\n  add column a int /* c */,\n  add column b int;"
    );
}

#[test]
fn a_comment_before_an_argument_comma_stays_before_the_comma() {
    for config in [FormatConfig::default(), leading_comma_config()] {
        for (sql, expected) in [
            (
                "select nullif(a /* c */, b);",
                "select nullif(a /* c */, b);",
            ),
            (
                "select xmlelement(name e /* c */, xmlattributes(a), b);",
                "select xmlelement(name e /* c */, xmlattributes(a), b);",
            ),
            (
                "select xmlelement(name e /* c */, b);",
                "select xmlelement(name e /* c */, b);",
            ),
            (
                "select xmlpi(name p /* c */, b);",
                "select xmlpi(name p /* c */, b);",
            ),
            (
                "select json_query(a /* c */, '$.b');",
                "select json_query(a /* c */, '$.b');",
            ),
        ] {
            assert_eq!(format_idempotently(sql, &config), expected);
        }
    }
}

#[test]
fn lists_that_wrote_their_own_commas_follow_the_comma_style() {
    assert_eq!(
        format_idempotently(
            "create table t (a int,\n-- c\nb int)",
            &leading_comma_config()
        ),
        "create table t (\n  a int\n  -- c\n  , b int\n);"
    );
    assert_eq!(
        format_idempotently(
            "alter table t add column a int, add column b int",
            &leading_comma_config()
        ),
        "alter table t\n  add column a int\n  , add column b int;"
    );
}

#[test]
fn a_comment_before_a_dml_keyword_stays_before_the_keyword() {
    for (sql, expected) in [
        (
            "select a /* c */ into t2 from t",
            "select a /* c */ into t2 from t;",
        ),
        (
            "insert into t values (1) /* c */ on conflict do nothing",
            "insert into t values (1) /* c */ on conflict do nothing;",
        ),
        (
            "insert into t values (1) on conflict (a) /* c */ do update set b = 1 /* d */ where t.b > 0",
            "insert into t values (1) on conflict (a) /* c */ do update set b = 1 /* d */ where t.b > 0;",
        ),
        (
            "insert into t values (1) on conflict (a) /* c */ where a > 0 do nothing",
            "insert into t values (1) on conflict (a) /* c */ where a > 0 do nothing;",
        ),
        (
            "merge into t using u on t.id = u.id when matched then delete /* d */ \
             when not matched then insert values (1)",
            "merge into t\nusing u\non t.id = u.id\nwhen matched then delete /* d */\n\
             when not matched by target then insert values (1);",
        ),
        (
            "merge into t using u on t.id = u.id when matched /* c */ then update set a = 1",
            "merge into t using u on t.id = u.id when matched /* c */ then update set a = 1;",
        ),
        (
            "merge into t using u on t.id = u.id when matched and t.a > 0 /* c */ \
             then update set a = 1",
            "merge into t using u on t.id = u.id when matched and t.a > 0 /* c */ then update set a = 1;",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

#[test]
fn a_comment_before_a_ddl_keyword_stays_before_the_keyword() {
    for (sql, expected) in [
        (
            "create index i on t /* c */ using btree (a) /* d */ where a > 0",
            "create index i on t /* c */ using btree (a) /* d */ where a > 0;",
        ),
        (
            "create view v /* c */ as select 1",
            "create view v /* c */\nas select 1;",
        ),
        (
            "create table t2 /* c */ as select 1",
            "create table t2 /* c */ as select 1;",
        ),
        (
            "create table t (a int) /* c */ with (fillfactor = 10)",
            "create table t (a int) /* c */ with (fillfactor = 10);",
        ),
        (
            "create table t (a int) /* c */ partition by range (a)",
            "create table t (a int) /* c */\npartition by range(a);",
        ),
        (
            "create policy p on t /* c */ for select to u /* d */ using (true) /* e */ \
             with check (true)",
            "create policy p\non t\nas permissive /* c */\nfor select\nto u /* d */\n\
             using (true) /* e */\nwith check (true);",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

/// The form of NORMALIZE, the isolation level of BEGIN and SET TRANSACTION, the namespaces of
/// XMLTABLE, a cast in FROM, the row of a multi-column assignment and the marks of a CTE's CYCLE
/// are printed by their statement, without `emit_node`. The comments attached to them were never
/// emitted, and the statement was refused.
#[test]
fn a_comment_next_to_a_word_its_statement_prints_itself_stays_there() {
    for (sql, expected) in [
        (
            "select normalize('foo', -- x\nnfkd)",
            &[",", "-- x", "nfkd"][..],
        ),
        ("select normalize(b, nfd/* x */)", &["nfd", "/* x */", ")"]),
        (
            "select 'foo' is -- x\nnfkc normalized",
            &["is", "-- x", "nfkc"],
        ),
        (
            "select 'foo' is nfkc -- x\nnormalized",
            &["nfkc", "-- x", "normalized"],
        ),
        (
            "select 'foo' is nfkc normalized -- x\nas n",
            &["normalized", ")", "-- x", "as"],
        ),
        (
            "begin isolation /* x */level serializable",
            &["isolation", "/* x */", "level"],
        ),
        (
            "begin isolation level /* x */serializable",
            &["level", "/* x */", "serializable"],
        ),
        (
            "begin isolation -- x\nlevel serializable",
            &["isolation", "-- x", "level"],
        ),
        (
            "begin isolation level -- x\nserializable",
            &["level", "-- x", "serializable"],
        ),
        (
            "begin isolation level read -- x\ncommitted",
            &["read", "-- x", "committed"],
        ),
        (
            "set transaction isolation level /* x */serializable",
            &["level", "/* x */", "serializable"],
        ),
        (
            "set transaction isolation level repeatable /* x */read",
            &["repeatable", "/* x */", "read"],
        ),
        (
            "select * from xmltable(-- x\nxmlnamespaces(default 'u'), '/r' passing 'x' columns a int)",
            &["(", "-- x", "xmlnamespaces"],
        ),
        (
            "select * from xmltable(xmlnamespaces(-- x\ndefault 'u'), '/r' passing 'x' columns a int)",
            &["(", "-- x", "default"],
        ),
        (
            "select * from xmltable(xmlnamespaces(default -- x\n'u'), '/r' passing 'x' columns a int)",
            &["default", "-- x", "'u'"],
        ),
        (
            "select * from a, /* x */cast(1 as int4) as i4",
            &[",", "/* x */", "cast"],
        ),
        (
            "update t set (c, b) = /* x */('car', a + b)",
            &["=", "/* x */", "("],
        ),
        (
            "insert into t values (1) on conflict (k) do update set (a, b) = /* x */(excluded.a, 1)",
            &["=", "/* x */", "("],
        ),
        (
            "with recursive s(a) as (select 1) cycle a set c to point '(1,1)' -- x\n\
             default point '(0,0)' using p select * from s",
            &["'(1,1)'", "-- x", "default"],
        ),
        (
            "with recursive s(a) as (select 1) cycle a set c to point /* x */ '(1,1)' \
             default point '(0,0)' using p select * from s",
            &["point", "/* x */", "'(1,1)'"],
        ),
    ] {
        assert_comment_tokens(sql, expected);
    }
}

fn assert_comment_tokens(sql: &str, expected: &[&str]) {
    for output in format_both_layouts(sql) {
        let scan = pgls_query::scan(&output).unwrap();
        let tokens: Vec<_> = scan
            .tokens
            .iter()
            .map(|token| token.text(&output).unwrap().trim_end())
            .collect();
        assert!(
            tokens
                .windows(expected.len())
                .any(|window| window == expected),
            "expected consecutive tokens {expected:?} in:\n{output}"
        );
    }
}

#[test]
fn consecutive_comments_stay_in_order_before_case_keywords() {
    for (comments, first, second) in [
        ("/* first */ /* second */", "/* first */", "/* second */"),
        ("/* first */ -- second\n", "/* first */", "-- second"),
        ("-- first\n/* second */", "-- first", "/* second */"),
        ("\n-- first\n-- second\n", "-- first", "-- second"),
    ] {
        assert_comment_tokens(
            &format!("select case when a then 1 {comments} else 2 end from t"),
            &["1", first, second, "else", "2"],
        );
        assert_comment_tokens(
            &format!("select case when a {comments} then 1 else 2 end from t"),
            &["a", first, second, "then", "1"],
        );
        assert_comment_tokens(
            &format!("select case when a then 1 else 2 {comments} end from t"),
            &["2", first, second, "end"],
        );
    }
}

#[test]
fn consecutive_comments_stay_in_order_before_grant_and_revoke_keywords() {
    for (comments, first, second) in [
        ("/* first */ /* second */", "/* first */", "/* second */"),
        ("/* first */ -- second\n", "/* first */", "-- second"),
        ("-- first\n/* second */", "-- first", "/* second */"),
        ("\n-- first\n-- second\n", "-- first", "-- second"),
    ] {
        for (sql, previous, keyword) in [
            (format!("grant select {comments} on t to u"), "select", "on"),
            (format!("grant select on t {comments} to u"), "t", "to"),
            (
                format!("revoke select {comments} on t from u"),
                "select",
                "on",
            ),
            (format!("revoke select on t {comments} from u"), "t", "from"),
            (format!("grant r1 {comments} to u"), "r1", "to"),
            (format!("revoke r1 {comments} from u"), "r1", "from"),
        ] {
            assert_comment_tokens(&sql, &[previous, first, second, keyword]);
        }
    }
}

#[test]
fn comments_before_end_follow_the_complete_branch_expression() {
    for (expression, last_token) in [
        ("f(2)", ")"),
        ("array[1, 2]", "]"),
        ("2::integer", ")"),
        ("(select 2)", ")"),
    ] {
        for comments in ["/* last */", "\n-- last\n"] {
            let comment = comments.trim();
            for branch in ["then", "else"] {
                let sql = if branch == "then" {
                    format!("select case when a then {expression} {comments} end from t")
                } else {
                    format!("select case when a then 1 else {expression} {comments} end from t")
                };
                assert_comment_tokens(&sql, &[last_token, comment, "end"]);
            }
        }
    }
}

#[test]
fn comments_before_end_stay_with_the_case_they_close() {
    for branch in ["then", "else"] {
        let prefix = if branch == "then" {
            "select case when a then"
        } else {
            "select case when a then 1 else"
        };
        for (inner, outer) in [
            ("/* inner */", "/* outer */"),
            ("\n-- inner\n", "\n-- outer\n"),
        ] {
            let sql = format!(
                "{prefix} case when b then 'case end' else 3 {inner} end {outer} end from t"
            );
            assert_comment_tokens(&sql, &["3", inner.trim(), "end", outer.trim(), "end"]);
        }
    }
}

#[test]
fn consecutive_comments_before_end_stay_after_the_inner_case() {
    assert_comment_tokens(
        "select case when a then 1 else case when b then 2 else 3 end \
         /* first */ /* second */ end from t",
        &["end", "/* first */", "/* second */", "end"],
    );
}

#[test]
fn keyword_names_do_not_change_case_end_ownership() {
    for (expression, last_token) in [
        ("t.end", "\"end\""),
        ("t.case", "\"case\""),
        ("(select 2 end)", ")"),
        ("(select 2 as end)", ")"),
        ("(select 2 case)", ")"),
        ("(select 2 as case)", ")"),
    ] {
        assert_comment_tokens(
            &format!("select case when a then {expression} /* last */ end from t"),
            &[last_token, "/* last */", "end"],
        );
    }
}

#[test]
fn comments_between_rows_stay_in_place_with_leading_commas() {
    // A comment after a row's comma, then a comment on its own line: each stays with its row.
    let sql = "select * from (values\n(1),  -- one\n-- two\n(2),  -- three\n(3)) as v(x)";
    for line_width in [40, 80] {
        let config = FormatConfig {
            line_width,
            ..leading_comma_config()
        };
        format_idempotently(sql, &config);
    }
}

/// A `\r` ends a line comment for Postgres, so the comment after it, `--}\r--`, starts a line of
/// its own. Read as one line, it trailed `select -` and was printed where it changed what the
/// statement parses to. Found by the `formatter_roundtrip` fuzz target.
#[test]
fn a_carriage_return_ends_a_line_comment() {
    assert_eq!(
        format_idempotently("select-\t--}\r--\np", &FormatConfig::default()),
        "select\n  -\n  --\n  p --}\n;"
    );
}

/// A constant, a call, a type, an option, a constraint, a column or an assignment that its
/// statement prints itself, without `emit_node`: an interval's fields, a value of SET, the field
/// of EXTRACT, the call of CALL, ... The comments attached to it were never emitted, and the
/// statement was refused. So were the comments before a keyword that has no node, which lead the
/// node after it.
#[test]
fn a_comment_next_to_a_node_its_statement_prints_itself_stays_there() {
    for (sql, expected) in [
        (
            "select interval '3' /* x */ day",
            &["interval", "/* x */", "day"][..],
        ),
        (
            "select interval '1' day -- x\nto second",
            &["day", "-- x", "to"],
        ),
        ("set time zone -- x\n'+2'", &["zone", "-- x", "'+2'"]),
        ("set -- x\ntime zone '+2'", &["set", "-- x", "time"]),
        ("set datestyle = iso, /* x */ ymd", &[",", "/* x */", "ymd"]),
        (
            "set -- x\ntransaction read only",
            &["set", "-- x", "transaction"],
        ),
        (
            "set transaction -- x\nread only",
            &["transaction", "-- x", "read"],
        ),
        (
            "select extract(-- x\nday from now())",
            &["(", "-- x", "day"],
        ),
        ("update t set (-- x\nb, a) = (1, 2)", &["(", "-- x", "b"]),
        ("update t set (b, -- x\na) = (1, 2)", &[",", "-- x", "a"]),
        (
            "create function f(a int) returns table -- x\n(b int) language sql as $$ select 1 $$",
            &["table", "-- x", "("],
        ),
        ("call -- x\np()", &["call", "-- x", "p"]),
        (
            "create -- x\ncollation c from \"C\"",
            &["create", "-- x", "collation"],
        ),
        (
            "create collation c -- x\nfrom \"C\"",
            &["c", "-- x", "from"],
        ),
        (
            "alter table t alter column a set -- x\ngenerated by default",
            &["set", "-- x", "generated"],
        ),
        (
            "alter table t alter column a set generated by -- x\ndefault",
            &["by", "-- x", "default"],
        ),
        (
            "alter -- x\ndomain d add not null",
            &["alter", "-- x", "domain"],
        ),
        ("alter domain d add -- x\nnot null", &["add", "-- x", "not"]),
        (
            "alter table t alter c -- x\ntype bigint",
            &["c", "-- x", "type"],
        ),
        (
            "alter table t alter c type -- x\nbigint",
            &["type", "-- x", "bigint"],
        ),
        (
            "alter type t alter attribute a -- x\ntype bigint",
            &["a", "-- x", "type"],
        ),
        (
            "create table t of typ (-- x\na with options not null)",
            &["(", "-- x", "a"],
        ),
        (
            "create table t of typ (a -- x\nwith options not null)",
            &["a", "-- x", "with"],
        ),
    ] {
        assert_comment_tokens(sql, expected);
    }
}

/// A comment leading the first value of `SET a = b`, or the collation of `CREATE COLLATION a FROM
/// b`, may have been written before the name in front of it. Emitting it with the value would
/// move it past the name, so the statement is left as written.
#[test]
fn a_comment_that_may_be_before_a_name_refuses_the_statement() {
    for sql in [
        "set -- x\ndatestyle = iso",
        "set datestyle = -- x\niso",
        "create collation -- x\nc from \"C\"",
        "create collation c from -- x\n\"C\"",
    ] {
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ));
        assert!(
            matches!(result, Err(FormatError::UnplaceableComment { .. })),
            "{sql}: {result:?}"
        );
    }
}
