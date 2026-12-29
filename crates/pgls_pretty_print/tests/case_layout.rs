#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_pretty_print::{
    ClauseBodyStyle, CommaStyle, FormatConfig, FormatStatementParams, IndentStyle, KeywordCase,
    Layout, LogicalOperatorPlacement, format_statement,
};

fn expanded_config() -> FormatConfig {
    FormatConfig {
        line_width: 200,
        indent_size: 4,
        indent_style: IndentStyle::Tabs,
        keyword_case: KeywordCase::Upper,
        comma_style: CommaStyle::Leading,
        logical_operator_placement: LogicalOperatorPlacement::Leading,
        layout: Layout::Expanded,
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
    assert_eq!(first, second);
    first
}

fn assert_expanded_layout(sql: &str, expected: &str) {
    for line_width in [80, 200] {
        for indent_style in [IndentStyle::Tabs, IndentStyle::Spaces] {
            let expected = match indent_style {
                IndentStyle::Tabs => expected.to_string(),
                IndentStyle::Spaces => expected.replace('\t', "    "),
            };
            let config = FormatConfig {
                line_width,
                indent_style,
                ..expanded_config()
            };
            assert_eq!(format_idempotently(sql, &config), expected);
        }
    }
}

#[test]
fn expanded_simple_case_breaks_before_every_when() {
    let sql = "SELECT CASE payment_term WHEN 'DEPOSIT' THEN 'ADVANCE' \
               WHEN 'DUE' THEN 'ARREARS' ELSE 'OTHER' END AS payment_type;";
    let expected = "SELECT\n\
                    \tCASE payment_term\n\
                    \t\tWHEN 'DEPOSIT'\n\
                    \t\t\tTHEN 'ADVANCE'\n\
                    \t\tWHEN 'DUE'\n\
                    \t\t\tTHEN 'ARREARS'\n\
                    \t\tELSE 'OTHER'\n\
                    \tEND AS payment_type\n\
                    ;";

    assert_expanded_layout(sql, expected);
}

#[test]
fn expanded_searched_case_aligns_when_and_else_after_a_leading_comma() {
    let sql = "SELECT id, CASE WHEN bank_id IS NOT NULL THEN 'REMOVED' \
               ELSE change_reason END AS reason, other_value FROM leases;";
    let expected = "SELECT\n\
                    \tid\n\
                    \t, CASE\n\
                    \t\t  WHEN bank_id IS NOT NULL\n\
                    \t\t\t  THEN 'REMOVED'\n\
                    \t\t  ELSE change_reason\n\
                    \t  END AS reason\n\
                    \t, other_value\n\
                    FROM\n\
                    \tleases\n\
                    ;";
    assert_expanded_layout(sql, expected);
}

#[test]
fn expanded_nested_case_keeps_each_branch_at_its_own_indent() {
    let sql = "SELECT CASE status WHEN 'A' THEN \
               CASE WHEN enabled THEN 'active' ELSE 'paused' END \
               ELSE 'closed' END;";
    let expected = "SELECT\n\
                    \tCASE status\n\
                    \t\tWHEN 'A'\n\
                    \t\t\tTHEN CASE\n\
                    \t\t\t\tWHEN enabled\n\
                    \t\t\t\t\tTHEN 'active'\n\
                    \t\t\t\tELSE 'paused'\n\
                    \t\t\tEND\n\
                    \t\tELSE 'closed'\n\
                    \tEND\n\
                    ;";
    assert_expanded_layout(sql, expected);
}

#[test]
fn expanded_case_without_else_closes_at_the_case_indent() {
    let expected = "SELECT\n\
                    \tCASE\n\
                    \t\tWHEN enabled\n\
                    \t\t\tTHEN 'yes'\n\
                    \tEND\n\
                    ;";
    assert_expanded_layout("SELECT CASE WHEN enabled THEN 'yes' END;", expected);
}

#[test]
fn fit_case_stays_compact_when_it_fits() {
    for (sql, expected) in [
        (
            "SELECT CASE status WHEN 'A' THEN 'active' ELSE 'closed' END;",
            "select case status when 'A' then 'active' else 'closed' end;",
        ),
        (
            "SELECT CASE WHEN enabled THEN 'yes' END;",
            "select case when enabled then 'yes' end;",
        ),
    ] {
        assert_eq!(format_idempotently(sql, &FormatConfig::default()), expected);
    }
}

/// Column of the first non-blank character of the line that starts with `needle`.
fn column_of(output: &str, needle: &str) -> usize {
    let line = output
        .lines()
        .find(|line| line.trim_start().starts_with(needle))
        .unwrap_or_else(|| panic!("no line starting with {needle:?} in\n{output}"));
    line.len() - line.trim_start().len()
}

fn column_of_case(output: &str) -> usize {
    output
        .lines()
        .find_map(|line| line.find("case"))
        .expect("a line with case")
}

#[test]
fn expanded_case_aligns_from_where_it_starts_after_on() {
    let config = FormatConfig {
        layout: Layout::Expanded,
        clause_body_style: ClauseBodyStyle::Compact,
        indent_size: 4,
        ..Default::default()
    };
    let output = format_idempotently(
        "select * from t join u on case when t.a then t.b = u.b else t.c = u.c end",
        &config,
    );
    let case = column_of_case(&output);
    assert_eq!(column_of(&output, "when"), case + 4, "{output}");
    assert_eq!(column_of(&output, "then"), case + 8, "{output}");
    assert_eq!(column_of(&output, "else"), case + 4, "{output}");
    assert_eq!(column_of(&output, "end"), case, "{output}");
}

#[test]
fn expanded_case_aligns_from_where_it_starts_with_a_wide_indent() {
    for indent_style in [IndentStyle::Spaces, IndentStyle::Tabs] {
        let config = FormatConfig {
            layout: Layout::Expanded,
            clause_body_style: ClauseBodyStyle::Compact,
            indent_size: 8,
            indent_style: indent_style.clone(),
            ..Default::default()
        };
        let output = format_idempotently("select case when a then 1 else 2 end from t", &config);
        let expected = "select case\n               when a\n                       then 1\n               else 2\n       end\nfrom t;";
        let expected = match indent_style {
            IndentStyle::Spaces => expected.to_string(),
            // A tab per indent level that fits in the column, spaces for the rest.
            IndentStyle::Tabs => {
                "select case\n\t       when a\n\t\t       then 1\n\t       else 2\n       end\nfrom t;"
                    .to_string()
            }
        };
        assert_eq!(output, expected, "{indent_style:?}");
    }
}

#[test]
fn expanded_case_with_tabs_aligns_with_spaces_after_tabs() {
    let config = FormatConfig {
        layout: Layout::Expanded,
        indent_style: IndentStyle::Tabs,
        indent_size: 4,
        comma_style: CommaStyle::Leading,
        ..Default::default()
    };
    let output = format_idempotently("select a, case when b then 1 else 2 end from t", &config);
    assert_eq!(
        output,
        "select\n\ta\n\t, case\n\t\t  when b\n\t\t\t  then 1\n\t\t  else 2\n\t  end\nfrom\n\tt;"
    );
}

#[test]
fn when_condition_continuation_is_indented() {
    let config = FormatConfig {
        layout: Layout::Expanded,
        logical_operator_placement: LogicalOperatorPlacement::Leading,
        indent_size: 4,
        ..Default::default()
    };
    let output = format_idempotently(
        "select case when aaaa = 1 and bbbb = 2 then 'x' else 'y' end from t",
        &config,
    );
    assert_eq!(
        column_of(&output, "and"),
        column_of(&output, "when") + 4,
        "{output}"
    );

    // Fit layout indents the continuation the same way once the condition breaks.
    let config = FormatConfig {
        line_width: 40,
        ..Default::default()
    };
    let output = format_idempotently(
        "select case when first_condition_column = 1 and second_condition_column = 2 then 'x' else 'y' end from t",
        &config,
    );
    assert!(
        column_of(&output, "second_condition_column") > column_of(&output, "when"),
        "{output}"
    );
}

/// The example in `docs/features/formatting.md`.
#[test]
fn the_documented_expanded_case_layout() {
    let config = FormatConfig {
        layout: Layout::Expanded,
        comma_style: CommaStyle::Leading,
        logical_operator_placement: LogicalOperatorPlacement::Leading,
        ..Default::default()
    };
    assert_eq!(
        format_idempotently(
            "select id, case when status = 'active' and deleted_at is null then 'live' else 'archived' end as state from accounts",
            &config
        ),
        "select\n  id\n  , case\n      when status = 'active'\n        and deleted_at is null\n        then 'live'\n      else 'archived'\n    end as state\nfrom\n  accounts;"
    );
}

#[test]
fn expanded_case_nested_in_else_is_indented_from_else() {
    let sql = "SELECT CASE WHEN a THEN 1 ELSE CASE WHEN b THEN 2 ELSE 3 END END;";
    let expected = "SELECT\n\
                    \tCASE\n\
                    \t\tWHEN a\n\
                    \t\t\tTHEN 1\n\
                    \t\tELSE CASE\n\
                    \t\t\tWHEN b\n\
                    \t\t\t\tTHEN 2\n\
                    \t\t\tELSE 3\n\
                    \t\tEND\n\
                    \tEND\n\
                    ;";
    assert_expanded_layout(sql, expected);
}

/// Every level of a CASE nested in THEN moves right by two indents, so twenty levels stay within
/// a width of 100 with the default indent.
#[test]
fn deeply_nested_expanded_case_stays_within_the_width() {
    let mut sql = String::from("0");
    for level in 0..20 {
        sql = format!("case when c{level} > {level} then {sql} else {level} end");
    }
    let config = FormatConfig {
        layout: Layout::Expanded,
        ..Default::default()
    };
    let output = format_idempotently(&format!("select {sql} as x from t"), &config);
    let widest = output.lines().map(str::len).max().unwrap();
    assert!(widest <= 100, "{widest} columns:\n{output}");
}

/// `NULL` is a constant as a value, and a keyword in `NOT NULL` and `ON NULL INPUT`.
#[test]
fn null_follows_the_constant_case_only_as_a_value() {
    let config = FormatConfig {
        keyword_case: KeywordCase::Lower,
        constant_case: KeywordCase::Upper,
        ..Default::default()
    };
    for (sql, expected) in [
        ("select null, true", "select NULL, TRUE;"),
        (
            "create table t (a int not null default null)",
            "create table t (a int not null default NULL);",
        ),
        (
            "alter domain d set not null",
            "alter domain d set not null;",
        ),
        (
            "alter domain d drop not null",
            "alter domain d drop not null;",
        ),
        (
            "alter function f() called on null input",
            "alter function f() called on null input;",
        ),
        ("select a is null", "select a is null;"),
    ] {
        assert_eq!(format_idempotently(sql, &config), expected);
    }
}

#[test]
fn every_keyword_follows_the_keyword_case() {
    let config = FormatConfig {
        keyword_case: KeywordCase::Upper,
        line_width: 200,
        ..Default::default()
    };
    for expected in [
        "CREATE ROLE a SUPERUSER CREATEDB CREATEROLE LOGIN INHERIT REPLICATION BYPASSRLS;",
        "CREATE ROLE a NOSUPERUSER NOCREATEDB NOCREATEROLE NOLOGIN NOINHERIT NOREPLICATION NOBYPASSRLS;",
        "ALTER ROLE a SUPERUSER CREATEDB CREATEROLE LOGIN INHERIT REPLICATION BYPASSRLS;",
        "ALTER ROLE a NOSUPERUSER NOCREATEDB NOCREATEROLE NOLOGIN NOINHERIT NOREPLICATION NOBYPASSRLS;",
        "CREATE SEQUENCE s LOGGED;",
        "ALTER FUNCTION f() SUPPORT foo;",
        "CREATE OPERATOR CLASS o FOR TYPE int4 USING btree FAMILY fam AS OPERATOR 1 <;",
        "CREATE STATISTICS s ON a, b FROM t;",
        "CREATE POLICY p ON t AS RESTRICTIVE FOR SELECT TO public USING (true);",
        "CREATE POLICY p ON t AS PERMISSIVE FOR SELECT TO public USING (true);",
        "CREATE TYPE r AS RANGE (subtype = int4);",
        "CREATE TEMPORARY TABLE x ON COMMIT PRESERVE ROWS AS SELECT 1;",
    ] {
        assert_eq!(
            format_idempotently(&expected.to_ascii_lowercase(), &config),
            expected
        );
    }
}

#[test]
fn json_table_column_types_follow_the_type_case() {
    let config = FormatConfig {
        type_case: KeywordCase::Upper,
        ..Default::default()
    };
    assert_eq!(
        format_idempotently(
            "select * from json_table(a, '$' columns (b text path '$', c varchar(3) path '$', d \"char\" path '$'))",
            &config
        ),
        "select\n  *\nfrom\n  json_table(a, '$' columns (b TEXT path '$', c VARCHAR(3) path '$', d \"char\" path '$'));"
    );
}

#[test]
fn types_with_a_time_zone_follow_the_type_case() {
    let config = FormatConfig {
        type_case: KeywordCase::Upper,
        ..Default::default()
    };
    assert_eq!(
        format_idempotently(
            "create table t (a timestamp(3) with time zone, b time with time zone)",
            &config
        ),
        "create table t (\n  a TIMESTAMP(3) WITH TIME ZONE,\n  b TIME WITH TIME ZONE\n);"
    );
}
