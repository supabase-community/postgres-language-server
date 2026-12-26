use std::borrow::Cow;

use pgls_text_size::TextSize;

use crate::CompletionParams;

static SANITIZED_TOKEN: &str = "REPLACED_TOKEN";
static SANITIZED_TOKEN_WITH_QUOTE: &str = r#"REPLACED_TOKEN_WITH_QUOTE""#;

#[derive(Debug)]
pub(crate) struct SanitizedCompletionParams<'a> {
    pub position: TextSize,
    pub text: String,
    pub schema: &'a pgls_catalog::Snapshot,
    pub tree: Cow<'a, tree_sitter::Tree>,
}

pub fn benchmark_sanitization(params: CompletionParams) -> String {
    let params: SanitizedCompletionParams = params.into();
    params.text
}

pub(crate) fn remove_sanitized_token(it: &str) -> String {
    it.replace(SANITIZED_TOKEN_WITH_QUOTE, "")
        .replace(SANITIZED_TOKEN, "")
}

pub(crate) fn is_sanitized_token(node_under_cursor_txt: &str) -> bool {
    node_under_cursor_txt.replace('"', "") == SANITIZED_TOKEN
        || is_sanitized_token_with_quote(node_under_cursor_txt)
}

/// Whether the node under the cursor is a quoted identifier that the user hasn't closed: the
/// sanitized token with a quote closes it, as in `"MyREPLACED_TOKEN_WITH_QUOTE"`, or as just
/// `"REPLACED_TOKEN_WITH_QUOTE"` right after the opening quote.
pub(crate) fn is_unterminated_quote(node_under_cursor_txt: &str) -> bool {
    node_under_cursor_txt.len() > 1
        && node_under_cursor_txt.starts_with('"')
        && node_under_cursor_txt.ends_with(SANITIZED_TOKEN_WITH_QUOTE)
}

pub(crate) fn is_sanitized_token_with_quote(node_under_cursor_txt: &str) -> bool {
    if node_under_cursor_txt.len() <= 1 {
        return false;
    }

    // Node under cursor text will be "REPLACED_TOKEN_WITH_QUOTE".
    // The SANITIZED_TOKEN_WITH_QUOTE does not have the leading ".
    // We need to omit it from the txt.
    node_under_cursor_txt
        .strip_prefix('"')
        .is_some_and(|it| it == SANITIZED_TOKEN_WITH_QUOTE)
}

impl<'larger, 'smaller> From<CompletionParams<'larger>> for SanitizedCompletionParams<'smaller>
where
    'larger: 'smaller,
{
    fn from(mut params: CompletionParams<'larger>) -> Self {
        while !params.text.is_char_boundary(params.position.into())
            && params.position < TextSize::of(params.text.as_str())
        {
            params.position += TextSize::from(1);
        }

        if cursor_inbetween_nodes(&params.text, params.position)
            || cursor_prepared_to_write_token_after_last_node(&params.text, params.position)
            || cursor_before_semicolon(params.tree, params.position)
            || cursor_on_a_dot(&params.text, params.position)
            || cursor_between_parentheses(&params.text, params.position)
            || cursor_after_opening_parenthesis(&params.text, params.position)
            || cursor_after_opened_quote(&params.text, params.position)
            || cursor_in_unterminated_quote(&params.text, params.position)
        {
            SanitizedCompletionParams::with_adjusted_sql(params)
        } else {
            SanitizedCompletionParams::unadjusted(params)
        }
    }
}

impl<'larger, 'smaller> SanitizedCompletionParams<'smaller>
where
    'larger: 'smaller,
{
    fn with_adjusted_sql(params: CompletionParams<'larger>) -> Self {
        // the position is a byte offset: the text is walked by its bytes, not by its chars,
        // or a multi-byte char before the cursor puts the token after it
        let cursor_pos: usize = params.position.into();
        let mut sql = String::new();

        let has_uneven_quotes = params.text.chars().filter(|c| *c == '"').count() % 2 != 0;
        let mut opened_quote = false;
        let mut inserted = false;

        for (idx, c) in params.text.char_indices() {
            if c == '"' {
                opened_quote = !opened_quote;
            }

            if idx == cursor_pos {
                if opened_quote && has_uneven_quotes {
                    sql.push_str(SANITIZED_TOKEN_WITH_QUOTE);
                    opened_quote = false;
                } else {
                    sql.push_str(SANITIZED_TOKEN);
                }
                inserted = true;
            }

            sql.push(c);
        }

        if !inserted {
            // the cursor is outside the statement,
            // we want to push spaces until we arrive at the cursor position.
            // we'll then add the SANITIZED_TOKEN
            for _ in params.text.len()..cursor_pos {
                sql.push(' ');
            }
            if opened_quote && has_uneven_quotes {
                sql.push_str(SANITIZED_TOKEN_WITH_QUOTE);
            } else {
                sql.push_str(SANITIZED_TOKEN);
            }
        }

        let mut parser = tree_sitter::Parser::new();
        // tree-sitter returns no tree only when the parse is cancelled; then the completions use
        // the text as it is.
        let Some(tree) = parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .ok()
            .and_then(|()| parser.parse(sql.clone(), None))
        else {
            return Self::unadjusted(params);
        };

        Self {
            position: params.position,
            text: sql,
            schema: params.schema,
            tree: Cow::Owned(tree),
        }
    }

    fn unadjusted(params: CompletionParams<'larger>) -> Self {
        Self {
            position: params.position,
            text: params.text.clone(),
            schema: params.schema,
            tree: Cow::Borrowed(params.tree),
        }
    }
}

/// The char that ends right at the byte offset `position`, if any.
fn char_before(sql: &str, position: usize) -> Option<char> {
    sql.get(..position).and_then(|s| s.chars().next_back())
}

/// The char that starts at the byte offset `position`, if any.
fn char_at(sql: &str, position: usize) -> Option<char> {
    sql.get(position..).and_then(|s| s.chars().next())
}

/// Checks if the cursor is positioned inbetween two SQL nodes.
///
/// ```sql
/// select| from users; -- cursor "touches" select node. returns false.
/// select |from users; -- cursor "touches" from node. returns false.
/// select | from users; -- cursor is between select and from nodes. returns true.
/// vacuum (index_cleanup |) -- the next node is the closing parenthesis. returns true.
/// ```
fn cursor_inbetween_nodes(sql: &str, position: TextSize) -> bool {
    let position: usize = position.into();

    let previous_whitespace = char_before(sql, position).is_some_and(|c| c.is_ascii_whitespace());

    let next_node =
        char_at(sql, position).is_some_and(|c| c.is_ascii_whitespace() || [')', ','].contains(&c));

    previous_whitespace && next_node
}

/// Checks if the cursor is positioned after the last node,
/// ready to write the next token:
///
/// ```sql
/// select * from |   -- ready to write!
/// select * from|    -- user still needs to type a space
/// select * from  |  -- too far off.
/// ```
fn cursor_prepared_to_write_token_after_last_node(sql: &str, position: TextSize) -> bool {
    let cursor_pos: usize = position.into();
    cursor_pos == sql.len() + 1
}

fn cursor_on_a_dot(sql: &str, position: TextSize) -> bool {
    let position: usize = position.into();
    char_before(sql, position).is_some_and(|c| c == '.')
}

/// Checks if the cursor is right after an opening parenthesis, with no word after it yet:
///
/// ```sql
/// explain (|            -- returns true.
/// select count(| from   -- returns true.
/// select (|a)           -- the cursor is on `a`. returns false.
/// ```
fn cursor_after_opening_parenthesis(sql: &str, position: TextSize) -> bool {
    let position: usize = position.into();
    position > 0
        && sql.as_bytes().get(position - 1) == Some(&b'(')
        && sql[position..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_whitespace() || [')', ',', ';'].contains(&c))
}

fn cursor_before_semicolon(tree: &tree_sitter::Tree, position: TextSize) -> bool {
    let mut cursor = tree.walk();
    let mut leaf_node = tree.root_node();

    let byte: usize = position.into();

    // if the cursor escapes the root node, it can't be between nodes.
    if byte < leaf_node.start_byte() || byte >= leaf_node.end_byte() {
        return false;
    }

    loop {
        let child_idx = cursor.goto_first_child_for_byte(position.into());
        if child_idx.is_none() {
            break;
        }
        leaf_node = cursor.node();
    }

    // The semicolon node is on the same level as the statement:
    //
    // program [0..26]
    //   statement [0..19]
    //   ; [25..26]
    //
    // However, if we search for position 21, we'll still land on the semi node.
    // We must manually verify that the cursor is between the statement and the semi nodes.

    // if the last node is not a semi, the statement is not completed.
    if leaf_node.kind() != ";" {
        return false;
    }

    leaf_node
        .prev_named_sibling()
        .map(|n| n.end_byte() < byte)
        .unwrap_or(false)
}

fn cursor_between_parentheses(sql: &str, position: TextSize) -> bool {
    let position: usize = position.into();

    let mut level = 0;
    let mut tracking_open_idx = None;

    let mut matching_open_idx = None;
    let mut matching_close_idx = None;

    for (idx, char) in sql.char_indices() {
        if char == '(' {
            tracking_open_idx = Some(idx);
            level += 1;
        }

        if char == ')' {
            level -= 1;

            if tracking_open_idx.is_some_and(|it| it < position) && idx >= position {
                matching_open_idx = tracking_open_idx;
                matching_close_idx = Some(idx)
            }
        }
    }

    // invalid statement
    if level != 0 {
        return false;
    }

    // early check: '(|)'
    // however, we want to check this after the level nesting.
    if char_before(sql, position).is_some_and(|c| c == '(')
        && char_at(sql, position).is_some_and(|c| c == ')')
    {
        return true;
    }

    // not *within* parentheses
    if matching_open_idx.is_none() || matching_close_idx.is_none() {
        return false;
    }

    // use string indexing, because we can't `.rev()` after `.take()`
    let before = sql[..position]
        .to_string()
        .chars()
        .rev()
        .find(|c| !c.is_whitespace())
        .unwrap_or_default();

    let after = sql
        .get(position..)
        .unwrap_or_default()
        .chars()
        .find(|c| !c.is_whitespace())
        .unwrap_or_default();

    // (.. and |)
    let and_check_position = position.saturating_sub(4);
    let after_and_keyword = sql.is_char_boundary(and_check_position)
        && &sql[and_check_position..position] == "and "
        && after == ')';

    let after_eq_sign = before == '=' && after == ')';

    let head_of_list = before == '(' && after == ',';
    let end_of_list = before == ',' && after == ')';
    let between_list_items = before == ',' && after == ',';

    head_of_list || end_of_list || between_list_items || after_and_keyword || after_eq_sign
}

/// Whether the cursor is inside a quoted identifier that isn't closed, like `select * from "My|`.
/// The statement then gets the sanitized token with a closing quote at the cursor, as right after
/// an opening quote.
fn cursor_in_unterminated_quote(sql: &str, position: TextSize) -> bool {
    let Some(before) = sql.get(..usize::from(position)) else {
        return false;
    };
    let quotes = |text: &str| text.bytes().filter(|byte| *byte == b'"').count();
    quotes(before) % 2 == 1 && quotes(sql) % 2 == 1
}

/// How much of the text after the cursor [`end_with_open_quote`] splits first.
const AFTER_QUOTE_BYTES_MIN: usize = 4_096;

/// Where the statement `text` ends if the quoted identifier at the cursor is closed. `None` if
/// the cursor isn't in an unterminated one.
///
/// An open quote makes the rest of the file a part of the statement. The completions close the
/// quote at the cursor, and then the statement ends where it did before the quote was typed:
/// `select "| from t` still has its `from`, and the statements after it aren't completed.
///
/// Cost: a split of the statement up to the cursor and of [`AFTER_QUOTE_BYTES_MIN`] after it. If
/// the statement is longer, of twice as much, and so on.
pub fn end_with_open_quote(text: &str, position: TextSize) -> Option<TextSize> {
    if !cursor_in_unterminated_quote(text, position) {
        return None;
    }
    let (before, after) = text.split_at_checked(position.into())?;
    let mut len = AFTER_QUOTE_BYTES_MIN;
    loop {
        let split = after.get(..after.floor_char_boundary(len))?;
        // A name can't be empty.
        let closed = format!("{before}x\"{split}");
        let cursor = before.len() + 2;
        let end = pgls_statement_splitter::split(&closed)
            .ranges
            .iter()
            .map(|range| usize::from(range.end()))
            .find(|end| *end >= cursor)?
            - cursor;
        // The end of the part that was split isn't the end of the statement.
        if end < split.len() || split.len() == after.len() {
            // With a quote in the rest of the statement, its quotes would pair up differently.
            let quotes = after.get(..end)?.bytes().filter(|b| *b == b'"').count();
            return (quotes % 2 == 0)
                .then(|| TextSize::try_from(before.len() + end).ok())
                .flatten();
        }
        len *= 2;
    }
}

fn cursor_after_opened_quote(sql: &str, position: TextSize) -> bool {
    let position: usize = position.into();
    let mut opened_quote = false;
    let mut preceding_quote = false;

    for (idx, c) in sql.char_indices() {
        if idx == position && opened_quote && preceding_quote {
            return true;
        }

        if c == '"' {
            preceding_quote = true;
            opened_quote = !opened_quote;
        } else {
            preceding_quote = false;
        }
    }

    opened_quote && preceding_quote
}

#[cfg(test)]
mod tests {
    use pgls_catalog::Snapshot;
    use pgls_text_size::TextSize;

    use crate::{
        CompletionParams, SanitizedCompletionParams, is_sanitized_token_with_quote,
        sanitization::{
            cursor_after_opened_quote, cursor_after_opening_parenthesis, cursor_before_semicolon,
            cursor_between_parentheses, cursor_inbetween_nodes, cursor_on_a_dot,
            cursor_prepared_to_write_token_after_last_node, end_with_open_quote,
        },
    };

    fn get_test_params(input: &str, position: TextSize) -> CompletionParams<'_> {
        let mut ts = tree_sitter::Parser::new();
        ts.set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();

        let tree = Box::new(ts.parse(input, None).unwrap());
        let cache = Box::new(Snapshot::default());

        let leaked_tree = Box::leak(tree);
        let leaked_cache = Box::leak(cache);

        CompletionParams {
            position,
            schema: leaked_cache,
            catalog: None,
            search_path: &[],
            text: input.into(),
            tree: leaked_tree,
            function: None,
            plpgsql_slot: None,
        }
    }

    /// With an open quote, the statement ends where it does with the quote closed.
    #[test]
    fn finds_the_end_of_a_statement_with_an_open_quote() {
        let rest = "create table t (id int);\n".repeat(500);
        for (statement, after) in [
            ("select \"|", "\n\n"),
            ("select \"ab|", "\n"),
            ("select \"| from t;", "\n"),
            ("select \"|\nfrom t\nwhere \"a\" = 1;", "\n"),
            ("select 'é', \"é| from é;", "\n"),
        ] {
            let sql = format!("{statement}{after}{rest}");
            let cursor = sql.find('|').expect("a cursor");
            let sql = sql.replacen('|', "", 1);
            let end = end_with_open_quote(&sql, TextSize::try_from(cursor).expect("short"));
            assert_eq!(
                end.map(usize::from),
                Some(statement.len() - 1),
                "{statement}"
            );
        }

        // A statement longer than what is split first.
        let statement = format!("select \"| {} from t;", ", a".repeat(5_000));
        let sql = format!("{statement}\n{rest}").replacen('|', "", 1);
        assert_eq!(
            end_with_open_quote(&sql, 8.into()).map(usize::from),
            Some(statement.len() - 1)
        );

        // No open quote at the cursor.
        for sql in ["select \"a\" from t", "select a from t where \"b = 1"] {
            assert_eq!(end_with_open_quote(sql, 7.into()), None, "{sql}");
        }
    }

    #[test]
    fn should_keep_the_case_of_the_sql() {
        // Quoted identifiers like `"MyTable"` keep their case.
        let input = r#"SELECT  FROM "MyTable" WHERE ts = NOW();"#;
        let position = TextSize::new(7);

        let params = get_test_params(input, position);
        let sanitized = SanitizedCompletionParams::from(params);

        assert_eq!(
            sanitized.text,
            r#"SELECT REPLACED_TOKEN FROM "MyTable" WHERE ts = NOW();"#
        );
    }

    #[test]
    fn should_sanitize_with_opened_quotes() {
        {
            // select "email", "| from "auth"."users";
            let input = r#"select "email", " from "auth"."users";"#;
            let position = TextSize::new(17);

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                r#"select "email", "REPLACED_TOKEN_WITH_QUOTE" from "auth"."users";"#
            );
        }

        {
            // select * from "auth"."|; <-- with semi
            let input = r#"select * from "auth".";"#;
            let position = TextSize::new(22);

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                r#"select * from "auth"."REPLACED_TOKEN_WITH_QUOTE";"#
            );
        }

        {
            // select * from "auth"."| <-- without semi
            let input = r#"select * from "auth".""#;
            let position = TextSize::new(22);

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                r#"select * from "auth"."REPLACED_TOKEN_WITH_QUOTE""#
            );
        }
    }

    #[test]
    fn should_sanitize_inside_an_unterminated_quote() {
        // select * from "My|
        let input = r#"select * from "My"#;
        let sanitized = SanitizedCompletionParams::from(get_test_params(input, TextSize::new(17)));
        assert_eq!(
            sanitized.text,
            r#"select * from "MyREPLACED_TOKEN_WITH_QUOTE""#
        );

        // select "I| from "MyTable"
        let input = r#"select "I from "MyTable""#;
        let sanitized = SanitizedCompletionParams::from(get_test_params(input, TextSize::new(9)));
        assert_eq!(
            sanitized.text,
            r#"select "IREPLACED_TOKEN_WITH_QUOTE" from "MyTable""#
        );
    }

    #[test]
    fn should_not_complete_quote_if_we_are_inside_pair() {
        // select "email", "|  " from "auth"."users";
        // we have opened a quote, but it is already closed a couple of characters later
        let input = r#"select "email", "  " from "auth"."users";"#;
        let position = TextSize::new(17);

        let params = get_test_params(input, position);

        let sanitized = SanitizedCompletionParams::from(params);

        assert_eq!(
            sanitized.text,
            r#"select "email", "REPLACED_TOKEN  " from "auth"."users";"#
        );
    }

    #[test]
    fn should_not_use_quote_token_if_we_are_not_within_opened_quote() {
        // select "users".| from "users" join "public"."
        // we have an opened quote at the end, but the cursor is not within an opened quote
        let input = r#"select "users". from "users" join "public"."   "#;
        let position = TextSize::new(15);

        let params = get_test_params(input, position);

        let sanitized = SanitizedCompletionParams::from(params);

        assert_eq!(
            sanitized.text,
            r#"select "users".REPLACED_TOKEN from "users" join "public"."   "#
        );
    }

    #[test]
    fn test_cursor_inbetween_nodes() {
        // note: two spaces between select and from.
        let input = "select  from users;";

        // select | from users; <-- just right, one space after select token, one space before from
        assert!(cursor_inbetween_nodes(input, TextSize::new(7)));

        // select|  from users; <-- still on select token
        assert!(!cursor_inbetween_nodes(input, TextSize::new(6)));

        // select  |from users; <-- already on from token
        assert!(!cursor_inbetween_nodes(input, TextSize::new(8)));

        // select from users;|
        assert!(!cursor_inbetween_nodes(input, TextSize::new(19)));

        // vacuum (index_cleanup |) <-- before the closing parenthesis
        assert!(cursor_inbetween_nodes(
            "vacuum (index_cleanup )",
            TextSize::new(22)
        ));
        // insert into t (a |, b) <-- before a comma
        assert!(cursor_inbetween_nodes(
            "insert into t (a , b)",
            TextSize::new(17)
        ));
    }

    #[test]
    fn test_cursor_after_nodes() {
        let input = "select * from";

        // select * from| <-- still on previous token
        assert!(!cursor_prepared_to_write_token_after_last_node(
            input,
            TextSize::new(13)
        ));

        // select * from  | <-- too far off, two spaces afterward
        assert!(!cursor_prepared_to_write_token_after_last_node(
            input,
            TextSize::new(15)
        ));

        // select * |from  <-- it's within
        assert!(!cursor_prepared_to_write_token_after_last_node(
            input,
            TextSize::new(9)
        ));

        // select * from | <-- just right
        assert!(cursor_prepared_to_write_token_after_last_node(
            input,
            TextSize::new(14)
        ));
    }

    #[test]
    fn on_a_dot() {
        let input = "select * from private.";

        // select * from private.| <-- on a dot
        assert!(cursor_on_a_dot(input, TextSize::new(22)));

        // select * from private|. <-- before the dot
        assert!(!cursor_on_a_dot(input, TextSize::new(21)));

        // select * from private. | <-- too far off the dot
        assert!(!cursor_on_a_dot(input, TextSize::new(23)));
    }

    #[test]
    fn test_cursor_before_semicolon() {
        // Idx "13" is the exlusive end of `select * from` (first space after from)
        // Idx "18" is right where the semi is
        let input = "select * from     ;";

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("Error loading sql language");

        let tree = parser.parse(input, None).unwrap();

        // select * from     ;| <-- it's after the statement
        assert!(!cursor_before_semicolon(&tree, TextSize::new(19)));

        // select * from|    ; <-- still touches the from
        assert!(!cursor_before_semicolon(&tree, TextSize::new(13)));

        // anything is fine here
        // select * from |    ;
        // select * from  |   ;
        // select * from   |  ;
        // select * from    | ;
        // select * from     |;
        assert!(cursor_before_semicolon(&tree, TextSize::new(14)));
        assert!(cursor_before_semicolon(&tree, TextSize::new(15)));
        assert!(cursor_before_semicolon(&tree, TextSize::new(16)));
        assert!(cursor_before_semicolon(&tree, TextSize::new(17)));
        assert!(cursor_before_semicolon(&tree, TextSize::new(18)));
    }

    #[test]
    fn between_parentheses() {
        let input = "insert into instruments ()";

        // insert into (|) <- right in the parentheses
        assert!(cursor_between_parentheses(input, TextSize::new(25)));

        // insert into ()| <- too late
        assert!(!cursor_between_parentheses(input, TextSize::new(26)));

        // insert into |() <- too early
        assert!(!cursor_between_parentheses(input, TextSize::new(24)));

        let input = "insert into instruments (name, id, )";

        // insert into instruments (name, id, |) <-- we should sanitize the next column
        assert!(cursor_between_parentheses(input, TextSize::new(35)));

        // insert into instruments (name, id|, ) <-- we are still on the previous token.
        assert!(!cursor_between_parentheses(input, TextSize::new(33)));

        let input = "insert into instruments (name, , id)";

        // insert into instruments (name, |, id) <-- we can sanitize!
        assert!(cursor_between_parentheses(input, TextSize::new(31)));

        // insert into instruments (name, ,| id) <-- we are already on the next token
        assert!(!cursor_between_parentheses(input, TextSize::new(32)));

        let input = "insert into instruments (, name, id)";

        // insert into instruments (|, name, id) <-- we can sanitize!
        assert!(cursor_between_parentheses(input, TextSize::new(25)));

        // insert into instruments (,| name, id) <-- already on next token
        assert!(!cursor_between_parentheses(input, TextSize::new(26)));

        // bails on invalidly nested statements
        assert!(!cursor_between_parentheses(
            "insert into (instruments ()",
            TextSize::new(26)
        ));

        // can find its position in nested statements
        // "insert into instruments (name) values (a_function(name, |))",
        assert!(cursor_between_parentheses(
            "insert into instruments (name) values (a_function(name, ))",
            TextSize::new(56)
        ));

        // will sanitize after =
        assert!(cursor_between_parentheses(
            // create policy my_pol on users using (id = |),
            "create policy my_pol on users using (id = )",
            TextSize::new(42)
        ));

        // will sanitize after and
        assert!(cursor_between_parentheses(
            // create policy my_pol on users using (id = 1 and |),
            "create policy my_pol on users using (id = 1 and )",
            TextSize::new(48)
        ));

        // does not break if sql is really short
        assert!(!cursor_between_parentheses("(a)", TextSize::new(2)));
    }

    #[test]
    fn after_opening_parenthesis() {
        // explain (|
        assert!(cursor_after_opening_parenthesis(
            "explain (",
            TextSize::new(9)
        ));
        // select count(| from t
        assert!(cursor_after_opening_parenthesis(
            "select count( from t",
            TextSize::new(13)
        ));
        // explain |(
        assert!(!cursor_after_opening_parenthesis(
            "explain (",
            TextSize::new(8)
        ));
        // select (|a) <- already on `a`
        assert!(!cursor_after_opening_parenthesis(
            "select (a)",
            TextSize::new(8)
        ));
    }

    #[test]
    fn after_single_quote() {
        // select "|    <-- right after single quote
        assert!(cursor_after_opened_quote(r#"select ""#, TextSize::new(8)));
        // select "| from something;    <-- right after opening quote
        assert!(cursor_after_opened_quote(
            r#"select " from something;"#,
            TextSize::new(8)
        ));

        // select "user_id", "|    <-- right after opening quote
        assert!(cursor_after_opened_quote(
            r#"select "user_id", ""#,
            TextSize::new(19)
        ));
        // select "user_id, "| from something;    <-- right after opening quote
        assert!(cursor_after_opened_quote(
            r#"select "user_id", " from something;"#,
            TextSize::new(19)
        ));

        // select "user_id"| from something;    <-- after closing quote
        assert!(!cursor_after_opened_quote(
            r#"select "user_id" from something;"#,
            TextSize::new(16)
        ));

        // select ""| from something;    <-- after closing quote
        assert!(!cursor_after_opened_quote(
            r#"select "" from something;"#,
            TextSize::new(9)
        ));

        // select "user_id, " |from something;    <-- one off after opening quote
        assert!(!cursor_after_opened_quote(
            r#"select "user_id", " from something;"#,
            TextSize::new(20)
        ));
    }

    #[test]
    fn multibyte_characters() {
        is_sanitized_token_with_quote("é"); // should not panic

        {
            // cursor in the middle of multi-byte char
            // select * from "auth"."é|é; <-- cursor in the middle of the é multi-byte char
            let input = r#"select * from "auth"."é;"#;
            let position = TextSize::new(23);

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            // The quote isn't closed, so the token closes it after the char.
            assert_eq!(
                sanitized.text,
                r#"select * from "auth"."éREPLACED_TOKEN_WITH_QUOTE";"#
            );
            assert_eq!(sanitized.position, TextSize::new(24)); // adjusts the cursor position to end of multibyte char
        }

        {
            // cursor in front of multibyte char
            // select * from "auth"."|é; <-- cursor front of the é multi-byte char
            let input = r#"select * from "auth"."é;"#;
            let position = TextSize::new(22);

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                r#"select * from "auth"."REPLACED_TOKEN_WITH_QUOTE"é;"#
            );
            assert_eq!(sanitized.position, TextSize::new(22)); // leaves cursor position as is
        }

        {
            // multi-byte chars before the cursor: the position is a byte offset
            // select 'щщ', u.id from users u where u.|
            let input = "select 'щщ', u.id from users u where u.";
            let position = TextSize::new(input.len() as u32);

            assert!(cursor_on_a_dot(input, position));

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                "select 'щщ', u.id from users u where u.REPLACED_TOKEN"
            );
        }

        {
            // -- заказы
            // select | from users;
            let input = "-- заказы\nselect  from users;";
            let position = TextSize::new("-- заказы\nselect ".len() as u32);

            assert!(cursor_inbetween_nodes(input, position));

            let params = get_test_params(input, position);

            let sanitized = SanitizedCompletionParams::from(params);

            assert_eq!(
                sanitized.text,
                "-- заказы\nselect REPLACED_TOKEN from users;"
            );
        }

        {
            // select 'щ' in (|)
            let input = "select 'щ' in ()";
            let position = TextSize::new("select 'щ' in (".len() as u32);

            assert!(cursor_between_parentheses(input, position));
        }

        {
            let input = "insert into instruments (name, id, €,  )";
            let position = TextSize::new(36);

            let params = get_test_params(input, position);

            let _ = SanitizedCompletionParams::from(params); // should not panic
        }
    }
}
