use pgls_statement_splitter::plpgsql::PlpgsqlSlot;
use pgls_text_size::TextSize;

use pgls_treesitter::{TreeSitterContextParams, context::TreesitterContext};

use crate::{
    builder::CompletionBuilder,
    item::CompletionItem,
    providers::{
        DerivedColumns, complete_columns, complete_functions, complete_keywords,
        complete_named_arguments, complete_parameters, complete_plpgsql_keywords,
        complete_policies, complete_roles, complete_schemas, complete_tables, complete_types,
        visible_ctes,
    },
    relevance::scoring::SharedTableNames,
    sanitization::SanitizedCompletionParams,
};

pub const LIMIT: usize = 50;

pub struct CompletionParams<'a> {
    pub position: TextSize,
    pub schema: &'a pgls_catalog::Snapshot,
    /// The catalog as the statement sees it, to find the columns of its CTEs and subqueries.
    /// Without it, only the columns of `schema` are offered.
    pub catalog: Option<&'a pgls_catalog::Catalog>,
    /// The configured search path, to resolve the CTEs and subqueries of the statement.
    pub search_path: &'a [String],
    /// The explicit search path at the statement, with what `set search_path` before it in the
    /// file changed. Of the tables of a name that several schemas have, the columns of the one it
    /// finds are ranked first.
    pub session_search_path: &'a [String],
    pub text: String,
    pub tree: &'a tree_sitter::Tree,
    /// The SQL function whose body the statement is in. Its parameters are completed.
    pub function: Option<&'a pgls_resolve::FunctionContext>,
    /// Where the statement is in a PL/pgSQL body, if it is the word at the start of a statement
    /// of the body, where its keywords are completed too, or at the type of a declaration, where
    /// only types are.
    pub plpgsql_slot: Option<PlpgsqlSlot>,
}

#[tracing::instrument(level = "debug", skip_all, fields(
    text = params.text,
    position = params.position.to_string()
))]
pub fn complete(params: CompletionParams) -> Vec<CompletionItem> {
    let uses_upper_case = params
        .text
        .split_ascii_whitespace()
        // Special chars, numbers and letters like `日` have no case that tells how the keywords
        // are written.
        .any(|word| word.bytes().all(|byte| byte.is_ascii_uppercase()));

    let (catalog, search_path, session_search_path, function, plpgsql_slot) = (
        params.catalog,
        params.search_path,
        params.session_search_path,
        params.function,
        params.plpgsql_slot,
    );
    let sanitized_params = SanitizedCompletionParams::from(params);

    let ctx = TreesitterContext::to_complete(TreeSitterContextParams {
        position: sanitized_params.position,
        text: &sanitized_params.text,
        tree: &sanitized_params.tree,
        server_version_num: sanitized_params.schema.version.version_num,
    });

    let ctes = visible_ctes(&ctx);
    let mut builder = CompletionBuilder::new(&ctx);
    if plpgsql_slot == Some(PlpgsqlSlot::DataType) {
        complete_types(sanitized_params.schema, &mut builder);
        return builder.finish(&SharedTableNames::default());
    }

    let derived_columns = DerivedColumns::new(
        &ctx,
        sanitized_params.schema,
        catalog,
        search_path,
        function,
    );

    complete_tables(sanitized_params.schema, &ctes, &mut builder);
    complete_functions(sanitized_params.schema, &mut builder);
    complete_columns(sanitized_params.schema, &derived_columns, &mut builder);
    complete_parameters(&ctx, function, &mut builder);
    complete_named_arguments(&ctx, sanitized_params.schema, &mut builder);
    complete_schemas(&ctx, sanitized_params.schema, &mut builder);
    complete_policies(&ctx, sanitized_params.schema, &mut builder);
    complete_roles(&ctx, sanitized_params.schema, &mut builder);
    complete_keywords(&ctx, &mut builder, uses_upper_case);
    if plpgsql_slot == Some(PlpgsqlSlot::Statement) {
        complete_plpgsql_keywords(&mut builder, uses_upper_case);
    }

    builder.finish(&SharedTableNames::new(
        &ctx,
        sanitized_params.schema,
        catalog,
        session_search_path,
    ))
}

#[cfg(test)]
mod tests {
    use pgls_test_utils::QueryWithCursorPosition;
    use pgls_text_size::TextRange;
    use sqlx::{Executor, PgPool};

    use pgls_treesitter::{TreeSitterContextParams, context::TreesitterContext};

    use crate::{
        CompletionItemKind, CompletionParams, complete,
        test_helper::{get_test_deps, get_test_params},
    };

    /// Names of letters without a case, or with one that only Unicode knows, don't tell that the
    /// keywords are written in upper case.
    #[pgls_test_utils::db_test]
    async fn completes_keywords_in_the_case_of_the_statement(pool: PgPool) {
        pool.execute("create table 日本 (id int); create table é (id int);")
            .await
            .unwrap();

        for (sql, expected) in [
            ("select * from 日本 whe|", "where"),
            ("select * from é whe|", "where"),
            ("SELECT * FROM 日本 whe|", "WHERE"),
        ] {
            let query = sql.replacen(
                '|',
                &QueryWithCursorPosition::cursor_marker().to_string(),
                1,
            );
            let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
            let items = complete(get_test_params(&tree, &snapshot, query.as_str().into()));
            let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
            assert_eq!(labels, [expected], "{sql}");
        }
    }

    /// A word right before a dot or another token is completed, and accepting an item replaces
    /// only the word.
    #[pgls_test_utils::db_test]
    async fn completes_the_word_before_punctuation(pool: PgPool) {
        let setup = r#"
            create schema auth;
            create table auth.users (id int, email text, tags text[]);
            create table nodes (id int, parent_id int);
            create table notes (id int);
        "#;
        pool.execute(setup).await.unwrap();

        for (sql, label, applied) in [
            (
                "select * from au|.users",
                "auth",
                "select * from auth.users",
            ),
            (
                "select auth.us|.id from auth.users",
                "users",
                "select auth.users.id from auth.users",
            ),
            (
                "select * from nodes where id = no|.parent_id",
                "nodes",
                "select * from nodes where id = nodes.parent_id",
            ),
            (
                "select ta|[1] from auth.users",
                "tags",
                "select tags[1] from auth.users",
            ),
            (
                "select em|||'x' from auth.users",
                "email",
                "select email||'x' from auth.users",
            ),
        ] {
            let query = sql.replacen(
                '|',
                &QueryWithCursorPosition::cursor_marker().to_string(),
                1,
            );
            let text = sql.replacen('|', "", 1);
            let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
            let items = complete(get_test_params(&tree, &snapshot, query.as_str().into()));
            let item = items
                .iter()
                .find(|item| item.label == label)
                .unwrap_or_else(|| panic!("no {label} in {items:?} at {sql}"));
            let edit = item.completion_text.as_ref().expect("an edit");
            let mut result = text.clone();
            result.replace_range(std::ops::Range::<usize>::from(edit.range), &edit.text);
            assert_eq!(result, applied, "{sql}");

            // Only schemas qualify a relation, and no function or column qualifies a value.
            if text[usize::from(edit.range.end())..].starts_with('.') {
                for item in &items {
                    let qualifies = match item.kind {
                        CompletionItemKind::Schema => true,
                        // Of the tables, only those of the statement.
                        CompletionItemKind::Table => {
                            item.label == label && !sql.contains("from au|")
                        }
                        _ => false,
                    };
                    assert!(qualifies, "{item:?} at {sql}");
                }
            }

            // Every item replaces the word, and nothing after it.
            let cursor = u32::try_from(sql.find('|').expect("a cursor")).expect("short");
            let start = u32::try_from(
                text[..cursor as usize]
                    .rfind(['.', ' '])
                    .map_or(0, |at| at + 1),
            )
            .expect("short");
            for item in &items {
                assert_eq!(
                    item.completion_text.as_ref().map(|edit| edit.range),
                    Some(TextRange::new(start.into(), cursor.into())),
                    "{} at {sql}",
                    item.label
                );
            }
        }
    }

    /// In random text with characters of 1 to 4 bytes, next to each of more than one byte and before
    /// each dot, an edit is on character boundaries. Right after a name and before a token it replaces the name, and nothing after
    /// the cursor.
    #[test]
    fn completes_in_random_text() {
        const TEXTS: usize = 20;
        const NAMES: &[&str] = &["é", "数", "😀", "au", "us"];
        const PIECES: &[&str] = &[
            "é",
            "数",
            "😀",
            "größe",
            "日本",
            "a1",
            "au",
            "us",
            " ",
            " ",
            " ",
            "\n",
            ".",
            ".",
            ".",
            "[1]",
            "\"é\"",
            "\"a 😀\"",
            "'€'",
            "+",
            "->",
            "::",
            "*",
            ",",
            "(",
            ")",
            ";",
            "-- 😀\n",
            "auth",
            "users",
            "select ",
            "from ",
            "where ",
            "join ",
            "and ",
            "update ",
            "set ",
        ];
        let mut snapshot: pgls_catalog::Snapshot = serde_json::from_str(
            &pgls_postgres_regress::version(18)
                .expect("the fixtures of the version")
                .catalog_json(),
        )
        .expect("a catalog");
        // Names that match what is typed, with characters of several bytes.
        snapshot.functions.truncate(50);
        snapshot.columns.truncate(200);
        let public = snapshot.schemas.first().expect("a schema").clone();
        for name in ["é_app", "数_app", "😀_app", "auth", "us_app"] {
            let mut schema = public.clone();
            schema.name = name.to_owned();
            snapshot.schemas.push(schema);
        }
        for (table, name) in snapshot
            .tables
            .iter_mut()
            .zip(["é1", "数2", "😀3", "auth4", "users5"])
        {
            table.name = name.to_owned();
        }

        // splitmix64
        let mut state: u64 = 3;
        let mut random = |end: usize| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            usize::try_from((z ^ (z >> 31)) % end as u64).expect("small")
        };
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("the SQL grammar");
        let (mut edits, mut words) = (0, 0);
        for _ in 0..TEXTS {
            let [a, b, c] = std::array::from_fn(|_| NAMES[random(NAMES.len())]);
            let mut text = format!("select {a}.x, {b}.é from {c}.y ");
            for _ in 0..random(8) {
                text.push_str(PIECES[random(PIECES.len())]);
            }
            let tree = parser.parse(&text, None).expect("a tree");
            for (cursor, _) in text.char_indices().chain([(text.len(), ' ')]) {
                let (before, after) = text.split_at(cursor);
                let is_wide = |c: Option<char>| c.is_some_and(|c| !c.is_ascii());
                if !is_wide(before.chars().next_back())
                    && !is_wide(after.chars().next())
                    && !after.starts_with('.')
                {
                    continue;
                }
                let position = u32::try_from(cursor).expect("short").into();
                let ctx = TreesitterContext::to_complete(TreeSitterContextParams {
                    position,
                    text: &text,
                    tree: &tree,
                    server_version_num: None,
                });
                // Not where the text gets a token at the cursor before it is completed.
                let before_dot = ctx.completes_qualifier() && !text[..cursor].contains('"');
                let marker = QueryWithCursorPosition::cursor_marker().to_string();
                let items = complete(CompletionParams {
                    position,
                    text: text.clone(),
                    ..get_test_params(&tree, &snapshot, marker.as_str().into())
                });
                for item in items {
                    let Some(edit) = item.completion_text else {
                        continue;
                    };
                    let range = std::ops::Range::<usize>::from(edit.range);
                    assert!(
                        text.get(range.clone()).is_some() || range.start >= text.len(),
                        "{range:?} at {cursor} in {text:?}"
                    );
                    edits += 1;
                    if before_dot {
                        let word = text[..cursor]
                            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                            .next()
                            .expect("a word");
                        assert_eq!(text[range].to_owned(), word, "at {cursor} in {text:?}");
                        words += 1;
                    }
                }
            }
        }
        assert!(words >= TEXTS, "{edits} edits, {words} of words");
    }
}
