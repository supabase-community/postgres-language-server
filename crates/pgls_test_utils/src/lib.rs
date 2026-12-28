use std::fmt::Display;

// `#[db_test]` refers to this crate by name, also in its own tests.
extern crate self as pgls_test_utils;

pub mod db;
pub mod exhaustive;
pub mod pgbouncer;
pub mod rejecting_server;
pub mod scaling;

pub use pgls_test_macros::db_test;

pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./testdb_migrations");

static CURSOR_POS: char = '€';

#[derive(Clone)]
pub struct QueryWithCursorPosition {
    sql: String,
    position: usize,
}

impl QueryWithCursorPosition {
    pub fn cursor_marker() -> char {
        CURSOR_POS
    }

    pub fn get_text_and_position(&self) -> (usize, String) {
        (self.position, self.sql.clone())
    }
}

impl From<String> for QueryWithCursorPosition {
    fn from(value: String) -> Self {
        value.as_str().into()
    }
}

impl From<&str> for QueryWithCursorPosition {
    fn from(value: &str) -> Self {
        let marker = value.find(CURSOR_POS);
        debug_assert!(
            marker.is_some(),
            "Use `QueryWithCursorPosition::cursor_marker()` to insert cursor position into your Query."
        );
        let marker = marker.unwrap_or(value.len());

        // The cursor is an offset into the trimmed text.
        let sql = value.replace(CURSOR_POS, "");
        let leading_whitespace = sql.len() - sql.trim_start().len();
        QueryWithCursorPosition {
            position: marker.saturating_sub(leading_whitespace),
            sql: sql.trim().to_string(),
        }
    }
}

impl Display for QueryWithCursorPosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.sql)
    }
}

pub fn print_ts_tree(node: &tree_sitter::Node, source: &str, result: &mut String) {
    print_ts_tree_recur(node, source, 0, result, None);
}

fn print_ts_tree_recur(
    node: &tree_sitter::Node,
    source: &str,
    level: usize,
    result: &mut String,
    field_name: Option<&str>,
) {
    let indent = "  ".repeat(level);

    let node_text = node
        .utf8_text(source.as_bytes())
        .unwrap_or("NO_NAME")
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ");

    result.push_str(
        format!(
            "{}{} [{}..{}] '{}'{}{}\n",
            indent,
            node.kind(),
            node.start_position().column,
            node.end_position().column,
            node_text,
            field_name.map(|n| format!(" (@{n})")).unwrap_or("".into()),
            if node.is_missing() {
                " ***MISSING**"
            } else {
                ""
            }
        )
        .as_str(),
    );

    let mut cursor = node.walk();
    for (idx, child) in (0..).zip(node.children(&mut cursor)) {
        let field_name = node.field_name_for_child(idx);
        print_ts_tree_recur(&child, source, level + 1, result, field_name);
    }
}

#[cfg(test)]
mod tests {

    use super::QueryWithCursorPosition;

    #[test]
    fn input_query_should_extract_correct_position() {
        struct TestCase {
            query: String,
            expected_pos: usize,
            expected_sql_len: usize,
        }

        let cases = vec![
            TestCase {
                query: format!("select * from{}", QueryWithCursorPosition::cursor_marker()),
                expected_pos: 13,
                expected_sql_len: 13,
            },
            TestCase {
                query: format!("{}select * from", QueryWithCursorPosition::cursor_marker()),
                expected_pos: 0,
                expected_sql_len: 13,
            },
            TestCase {
                query: format!("select {} from", QueryWithCursorPosition::cursor_marker()),
                expected_pos: 7,
                expected_sql_len: 12,
            },
            // The cursor is an offset into the trimmed text.
            TestCase {
                query: format!(
                    "\n    select * from{}\n",
                    QueryWithCursorPosition::cursor_marker()
                ),
                expected_pos: 13,
                expected_sql_len: 13,
            },
            TestCase {
                query: format!(
                    "  {}  select * from",
                    QueryWithCursorPosition::cursor_marker()
                ),
                expected_pos: 0,
                expected_sql_len: 13,
            },
        ];

        for case in cases {
            let query = QueryWithCursorPosition::from(case.query.as_str());
            assert_eq!(query.position, case.expected_pos);
            assert_eq!(query.sql.len(), case.expected_sql_len);
        }
    }
}
