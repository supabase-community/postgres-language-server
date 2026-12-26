use std::{borrow::Cow, sync::Arc};

use pgls_completions::CompletionItem;
use pgls_fs::PgLSPath;
use pgls_query_ext::function_body::{OffsetMap, Quoting};
use pgls_statement_splitter::plpgsql::PlpgsqlSlot;
use pgls_text_size::TextSize;

use crate::workspace::{Document, DocumentStatement};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GetCompletionsParams {
    pub project_key: crate::workspace::ProjectKey,
    /// The File for which a completion is requested.
    pub path: PgLSPath,
    /// The Cursor position in the file for which a completion is requested.
    pub position: TextSize,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CompletionsResult {
    pub(crate) items: Vec<CompletionItem>,
}

impl CompletionsResult {
    /// The completions of the statement `stmt`, whose ranges are relative to its text, with the
    /// ranges in the document. In the body of a function in a string constant, the text is
    /// escaped like the body, see [`OffsetMap::escape`]. An item without a text edit, which the
    /// client inserts as its label, is left out if its label would need escaping.
    pub(crate) fn in_document(items: Vec<CompletionItem>, stmt: &DocumentStatement) -> Self {
        let items = items
            .into_iter()
            .filter_map(|mut item| {
                match &mut item.completion_text {
                    Some(text_edit) => {
                        text_edit.range = stmt.document_range(text_edit.range);
                        if let Cow::Owned(escaped) =
                            escape(stmt.offsets(), &text_edit.text, text_edit.is_snippet)
                        {
                            text_edit.text = escaped;
                        }
                    }
                    None if stmt.offsets().escape(&item.label) != item.label => return None,
                    None => {}
                }
                Some(item)
            })
            .collect();

        Self { items }
    }
}

/// `text` as it is written in the source of a statement with the offsets `offsets`. In a
/// snippet, `$`, `{` and `}` are the snippet's syntax, and a backslash is written `\\`.
fn escape<'a>(offsets: &OffsetMap, text: &'a str, is_snippet: bool) -> Cow<'a, str> {
    if !is_snippet {
        return offsets.escape(text);
    }
    if offsets.quoting() == Quoting::None {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        if matches!(c, '$' | '{' | '}') {
            escaped.push(c);
            continue;
        }
        for c in offsets.escape(c.encode_utf8(&mut [0; 4])).chars() {
            if c == '\\' {
                escaped.push('\\');
            }
            escaped.push(c);
        }
    }
    Cow::Owned(escaped)
}

impl IntoIterator for CompletionsResult {
    type Item = CompletionItem;
    type IntoIter = <Vec<CompletionItem> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

/// The statement at `position` with the quoted identifier there closed, with its tree, see
/// [`Document::completion_statement_with_closed_quote`]. Its completions are found much faster
/// than those of [`get_statement_for_completions`], which are only needed if there are none.
pub(crate) fn get_statement_with_closed_quote(
    doc: &Document,
    position: TextSize,
) -> Option<(DocumentStatement, Arc<tree_sitter::Tree>)> {
    doc.completion_statement_with_closed_quote(&statement_at(doc, position)?, position)
}

/// The statement that a completion at `position` completes, with its tree, and where it is in
/// a PL/pgSQL body if it is a word there, see [`Document::completion_statement`].
pub(crate) fn get_statement_for_completions(
    doc: &Document,
    position: TextSize,
) -> Option<(
    DocumentStatement,
    Arc<tree_sitter::Tree>,
    Option<PlpgsqlSlot>,
)> {
    doc.completion_statement(statement_at(doc, position)?, position)
}

/// The innermost statement of the document that a completion at `position` can be in.
fn statement_at(doc: &Document, position: TextSize) -> Option<DocumentStatement> {
    // Only whether the document has no statement, one, or more matters.
    let count = doc.statements().take(2).count();
    // no arms no cookies
    if count == 0 {
        return None;
    }

    let mut eligible_statements = doc.statements_near(position);

    if count == 1 {
        eligible_statements.next()
    } else {
        let mut prev_stmt: Option<DocumentStatement> = None;

        for current_stmt in eligible_statements {
            /*
             * If we have multiple statements, we want to make sure that we do not overlap
             * with the next one.
             *
             * select 1 |select 1;
             *
             * This is however ok if the current statement is a child of the previous one,
             * such as in CREATE FUNCTION bodies, or inside it, such as the SQL of an EXECUTE
             * inside its string constant.
             */
            if prev_stmt.as_ref().is_some_and(|prev| {
                current_stmt.range().contains(position)
                    && !current_stmt.is_embedded_in(prev)
                    && !prev.range().contains_range(current_stmt.range())
            }) {
                return None;
            }

            prev_stmt = Some(current_stmt)
        }

        prev_stmt
    }
}

#[cfg(test)]
mod tests {
    use pgls_completions::{CompletionItem, CompletionItemKind, CompletionText};
    use pgls_text_size::{TextRange, TextSize};

    use crate::workspace::{Document, Generations};

    use super::{CompletionsResult, get_statement_for_completions};

    use pgls_test_utils::QueryWithCursorPosition;

    fn get_doc_and_pos(sql: &str) -> (Document, TextSize) {
        let pos = sql
            .find(QueryWithCursorPosition::cursor_marker())
            .expect("Please add cursor position to test sql");

        let pos: u32 = pos.try_into().unwrap();

        (
            Document::new(
                sql.replace(QueryWithCursorPosition::cursor_marker(), ""),
                5,
                &mut Generations::default(),
            ),
            TextSize::new(pos),
        )
    }

    /// The completions of a statement in the body of `function` at the cursor, with their
    /// text, and how they come out in the document.
    fn completed(function: &str, texts: &[(&str, bool)]) -> Vec<(String, String)> {
        let (doc, position) = get_doc_and_pos(function);
        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("a statement at the cursor");
        assert!(stmt.is_embedded(), "the body of the function");
        let at = stmt.statement_offset(position);
        let items = texts
            .iter()
            .map(|(text, is_snippet)| CompletionItem {
                label: (*text).to_string(),
                description: String::new(),
                preselected: false,
                kind: CompletionItemKind::Column,
                sort_text: String::new(),
                detail: None,
                completion_text: Some(CompletionText {
                    text: (*text).to_string(),
                    range: TextRange::empty(at),
                    is_snippet: *is_snippet,
                }),
            })
            .collect();
        CompletionsResult::in_document(items, &stmt)
            .into_iter()
            .map(|item| {
                let edit = item.completion_text.expect("a text edit");
                assert_eq!(edit.range, TextRange::empty(position));
                (item.label, edit.text)
            })
            .collect()
    }

    #[test]
    fn completions_in_quoted_bodies_are_escaped() {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let texts = [
            ("it's", false),
            (r"a\b", false),
            (r"f(${1:it's}, ${2:a\b})", true),
        ];
        assert_eq!(
            completed(
                &format!(
                    "create function f() returns int language sql as 'select {cursor} from t'"
                ),
                &texts
            ),
            [
                ("it's".into(), "it''s".into()),
                (r"a\b".into(), r"a\b".into()),
                (
                    r"f(${1:it's}, ${2:a\b})".into(),
                    r"f(${1:it''s}, ${2:a\\b})".into()
                ),
            ]
        );
        assert_eq!(
            completed(
                &format!(
                    "create function f() returns int language sql as E'select {cursor} from t'"
                ),
                &texts
            ),
            [
                ("it's".into(), "it''s".into()),
                (r"a\b".into(), r"a\\b".into()),
                (
                    r"f(${1:it's}, ${2:a\b})".into(),
                    r"f(${1:it''s}, ${2:a\\\\b})".into()
                ),
            ]
        );
        // A dollar-quoted body needs no escaping.
        assert_eq!(
            completed(
                &format!(
                    "create function f() returns int language sql as $$ select {cursor} from t $$"
                ),
                &texts
            ),
            texts.map(|(text, _)| (text.to_string(), text.to_string()))
        );
    }

    #[test]
    fn completions_without_an_edit_that_need_escaping_are_left_out() {
        let (doc, position) = get_doc_and_pos(&format!(
            "create function f() returns int language sql as 'select {} from t'",
            QueryWithCursorPosition::cursor_marker()
        ));
        let (stmt, _, _) = get_statement_for_completions(&doc, position).expect("a statement");
        let item = |label: &str| CompletionItem {
            label: label.to_string(),
            description: String::new(),
            preselected: false,
            kind: CompletionItemKind::Schema,
            sort_text: String::new(),
            detail: None,
            completion_text: None,
        };
        let labels: Vec<String> =
            CompletionsResult::in_document(vec![item("public"), item("it's")], &stmt)
                .into_iter()
                .map(|item| item.label)
                .collect();
        assert_eq!(labels, ["public"]);
    }

    #[test]
    fn finds_matching_statement() {
        let sql = format!(
            r#"
            select * from users;

            update {}users set email = 'myemail@com';

            select 1;
        "#,
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(sql.as_str());

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert_eq!(doc.sql(&stmt), "update users set email = 'myemail@com';")
    }

    #[test]
    fn does_not_break_when_no_statements_exist() {
        let sql = QueryWithCursorPosition::cursor_marker().to_string();

        let (doc, position) = get_doc_and_pos(sql.as_str());

        assert!(get_statement_for_completions(&doc, position).is_none());
    }

    #[test]
    fn does_not_return_overlapping_statements_if_too_close() {
        let sql = format!(
            "select * from {}select 1;",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(sql.as_str());

        // make sure these are parsed as two
        assert_eq!(doc.statements().count(), 2);

        assert!(get_statement_for_completions(&doc, position).is_none());
    }

    #[test]
    fn is_fine_with_spaces() {
        let sql = format!(
            "select * from     {}     ;",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(sql.as_str());

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert_eq!(doc.sql(&stmt), "select * from          ;")
    }

    #[test]
    fn considers_offset() {
        let sql = format!("select * from {}", QueryWithCursorPosition::cursor_marker());

        let (doc, position) = get_doc_and_pos(sql.as_str());

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert_eq!(doc.sql(&stmt), "select * from")
    }

    #[test]
    fn identifies_nested_stmts() {
        let sql = format!(
            r#"
            create or replace function one()
            returns integer
            language sql
            as $$
                select {} from cool;
            $$;
        "#,
            QueryWithCursorPosition::cursor_marker()
        );

        let sql = sql.trim();

        let (doc, position) = get_doc_and_pos(sql);

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert_eq!(doc.sql(&stmt).trim(), "select  from cool;")
    }

    #[test]
    fn identifies_constant_dynamic_sql() {
        let sql = format!(
            "create function one() returns void language plpgsql as $$\nbegin\n  execute 'select {} from cool';\nend $$;",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(&sql);

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert!(stmt.is_plpgsql());
        assert_eq!(doc.sql(&stmt), "select  from cool");
    }

    #[test]
    fn identifies_statements_of_plpgsql_bodies() {
        let sql = format!(
            "create function one() returns void language plpgsql as $$\nbegin\n  perform 1;\n  select {} from cool;\nend $$;",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(&sql);

        let (stmt, _, _) =
            get_statement_for_completions(&doc, position).expect("Expected Statement");

        assert!(stmt.is_plpgsql());
        assert_eq!(doc.sql(&stmt), "select  from cool");
    }

    #[test]
    fn completes_in_plpgsql_bodies_only_in_their_statements() {
        let sql = "create function one(n int) returns int language plpgsql as $$
declare
  total int := n;
begin
  if total > 0 then
    total := total + 1;
  end if;
  return total;
end $$;";
        let doc = Document::new(sql.to_owned(), 1, &mut Generations::default());
        let at = |needle: &str, offset: usize| {
            let position = sql.find(needle).expect(needle) + offset;
            get_statement_for_completions(&doc, TextSize::new(position as u32))
                .map(|(stmt, _, _)| sql[stmt.range()].to_owned())
        };

        // In and at the end of a statement or expression.
        assert_eq!(at("total > 0", 2).as_deref(), Some("total > 0"));
        assert_eq!(at("total > 0", 9).as_deref(), Some("total > 0"));
        assert_eq!(
            at("total := total + 1", 18).as_deref(),
            Some("total := total + 1")
        );
        // Not after it, in its `;` or keyword, between statements or in the declarations.
        for (needle, offset) in [
            ("total > 0", 10),
            ("total := total + 1;", 19),
            ("end if", 0),
            ("total int", 2),
            ("begin", 3),
            ("end $$", 2),
        ] {
            assert_eq!(at(needle, offset), None, "{needle} + {offset}");
        }
        // The rest of the function is the `CREATE FUNCTION`.
        assert_eq!(at("returns", 2).as_deref(), Some(sql));
    }

    /// PL/pgSQL compiles an assignment and a `PERFORM` with nothing typed after their head yet.
    /// The expression ends right after its head, and the cursor after it is where the next token
    /// is written, like after an unterminated statement.
    #[test]
    fn completes_after_the_head_of_an_empty_plpgsql_expression() {
        for (body, head) in [("total := |;", "total :="), ("perform |;", "perform")] {
            let sql = format!(
                "create function one(n int) returns int language plpgsql as $$\ndeclare total int;\nbegin\n  {body}\n  return total;\nend $$;"
            );
            let position = sql.find('|').unwrap();
            let sql = sql.replace('|', "");
            let doc = Document::new(sql.clone(), 1, &mut Generations::default());
            let position = TextSize::new(position as u32);
            let (stmt, _, _) =
                get_statement_for_completions(&doc, position).expect("the statement at the cursor");
            assert!(stmt.is_plpgsql(), "{body}");
            assert_eq!(&sql[stmt.range()], head, "{body}");
            assert_eq!(
                stmt.statement_offset(position),
                TextSize::of(doc.sql(&stmt)) + TextSize::from(1),
                "{body}"
            );
        }

        // PL/pgSQL rejects an `IF` or a `RETURN` of a value with nothing typed yet, so they are
        // never in a body that compiles.
        for body in [
            "if | then null; end if;",
            "if |; then null; end if;",
            "return |;",
        ] {
            let sql = format!(
                "create function one(n int) returns int language plpgsql as $$\nbegin\n  {body}\n  return n;\nend $$;"
            )
            .replace('|', "");
            assert!(pgls_query::parse_plpgsql(&sql).is_err(), "{body}");
        }
    }

    #[test]
    fn completes_in_plpgsql_bodies_that_do_not_compile_from_their_text() {
        let sql = "select 1;
create function one(n int) returns int language plpgsql as $$
declare
  total int := n;
begin
  select count(*) into total from users where id = 
  return total;
end $$;";
        let doc = Document::new(sql.to_owned(), 1, &mut Generations::default());
        let position = sql.find("id = ").unwrap() + "id = ".len();
        let (stmt, tree, _) = get_statement_for_completions(&doc, TextSize::new(position as u32))
            .expect("the statement at the cursor");
        // It ends at its last token, and the cursor is where the next one is written.
        assert_eq!(
            &sql[stmt.range()],
            "select count(*) into total from users where id ="
        );
        assert_eq!(
            stmt.statement_offset(TextSize::new(position as u32)),
            TextSize::of(doc.sql(&stmt)) + TextSize::from(1)
        );
        assert_eq!(doc.sql(&stmt), &sql[stmt.range()]);
        assert_eq!(tree.root_node().end_byte(), doc.sql(&stmt).len());
        let function = stmt.function().expect("the function");
        assert_eq!(function.params.len(), 1);
        let names: Vec<_> = function
            .plpgsql
            .as_ref()
            .expect("the names in scope")
            .visible_variables()
            .into_iter()
            .map(|variable| (variable.name.as_str(), variable.type_name.as_deref()))
            .collect();
        assert_eq!(names, [("total", Some("int")), ("found", Some("bool"))]);
        // The statement isn't one of the document's: the walk and the rules don't see it.
        assert!(doc.statements().all(|other| other.id() != stmt.id()));

        // Between statements and in the declarations, nothing; outside of the body, the
        // `CREATE FUNCTION`.
        let at = |needle: &str| {
            let position = sql.find(needle).expect(needle);
            get_statement_for_completions(&doc, TextSize::new(position as u32))
                .map(|(stmt, _, _)| sql[stmt.range()].to_owned())
        };
        assert_eq!(at("total int"), None);
        assert_eq!(at("end $$"), None);
        assert_eq!(at("returns").as_deref(), sql.get(10..));
    }

    /// Finding the statement at the cursor in a body that doesn't compile scans the body and
    /// parses the statement with tree-sitter on every request, on top of what any completion
    /// costs: splitting the file and parsing the top-level statement at the cursor, which are
    /// cached. A file of 2,200 PL/pgSQL functions has about 20,000 statements and expressions.
    #[test]
    fn completes_in_a_plpgsql_body_that_does_not_compile_in_a_large_file() {
        let function = |i: usize, condition: &str| {
            format!(
                "create function f{i}(a int) returns int language plpgsql as $$
declare
  b int := a + {i};
begin
  insert into plpgsql_timing values (a);
  if {condition} then
    b := b + 1;
  end if;
  for i in 1..b loop b := b - i; end loop;
  return b;
end $$;\n"
            )
        };
        let mut sql: String = (0..2_199).map(|i| function(i, "b > 0")).collect();
        sql.push_str(&function(2_199, "b > "));
        let position = TextSize::new(u32::try_from(sql.rfind("b > ").unwrap() + 4).unwrap());
        let doc = Document::new(sql, 1, &mut Generations::default());

        let find = || {
            let start = std::time::Instant::now();
            let (stmt, _, _) =
                get_statement_for_completions(&doc, position).expect("the statement");
            assert_eq!(doc.sql(&stmt), "SELECT b >");
            start.elapsed()
        };
        let first = find();
        let next = find();
        eprintln!("first: {first:?}, next: {next:?}");
        assert!(next < std::time::Duration::from_secs(1), "{next:?}");
    }

    #[test]
    fn does_not_consider_too_far_offset() {
        let sql = format!(
            "select * from  {}",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(sql.as_str());

        assert!(get_statement_for_completions(&doc, position).is_none());
    }

    #[test]
    fn does_not_consider_offset_if_statement_terminated_by_semi() {
        let sql = format!(
            "select * from users;{}",
            QueryWithCursorPosition::cursor_marker()
        );

        let (doc, position) = get_doc_and_pos(sql.as_str());

        assert!(get_statement_for_completions(&doc, position).is_none());
    }

    /// Looking only at the statements around the cursor finds the same statement as filtering
    /// all statements of the document, at every position.
    #[test]
    fn finds_the_statement_like_a_filter_over_all_statements() {
        let sql = "select 1;\nselect * from\nselect 2 select 3;\n\ncreate function f() returns int language sql as $$ select 4; select  $$;\ninsert into t values (1)\n\nupdate t set a = 1;select\n";
        let doc = Document::new(sql.into(), 1, &mut Generations::default());
        for position in 0..=sql.len() {
            let position = TextSize::new(position as u32);
            // The lookup before it filtered all statements: those that contain the position,
            // or end at most two characters before it without a semicolon.
            let mut statements = doc.statements().filter(|stmt| {
                let range = stmt.range();
                let range = if doc.sql(stmt).ends_with(';') {
                    range
                } else {
                    range.checked_expand_end(2.into()).unwrap_or(range)
                };
                range.contains(position)
            });
            let mut expected: Option<crate::workspace::DocumentStatement> = None;
            for current in statements.by_ref() {
                if expected.as_ref().is_some_and(|previous| {
                    current.range().contains(position) && !current.is_embedded_in(previous)
                }) {
                    expected = None;
                    break;
                }
                expected = Some(current);
            }
            assert_eq!(
                get_statement_for_completions(&doc, position)
                    .map(|(stmt, _, _)| (stmt.id().clone(), stmt.range())),
                expected.map(|stmt| (stmt.id().clone(), stmt.range())),
                "at {position:?}"
            );
        }
    }
}
