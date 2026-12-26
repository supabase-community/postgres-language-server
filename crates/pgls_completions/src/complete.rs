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
    },
    sanitization::SanitizedCompletionParams,
};

pub const LIMIT: usize = 50;

pub struct CompletionParams<'a> {
    pub position: TextSize,
    pub schema: &'a pgls_catalog::Snapshot,
    /// The catalog as the statement sees it, to find the columns of its CTEs and subqueries.
    /// Without it, only the columns of `schema` are offered.
    pub catalog: Option<&'a pgls_catalog::Catalog>,
    /// The explicit search path of the session.
    pub search_path: &'a [String],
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
        // filter out special chars and numbers
        .filter(|word| word.chars().all(|c| c.is_alphabetic()))
        .any(|t| t == t.to_ascii_uppercase());

    let (catalog, search_path, function, plpgsql_slot) = (
        params.catalog,
        params.search_path,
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

    let mut builder = CompletionBuilder::new(&ctx);
    if plpgsql_slot == Some(PlpgsqlSlot::DataType) {
        complete_types(sanitized_params.schema, &mut builder);
        return builder.finish();
    }

    let derived_columns = DerivedColumns::new(&ctx, catalog, search_path, function);

    complete_tables(sanitized_params.schema, &mut builder);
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

    builder.finish()
}

#[cfg(test)]
mod tests {
    use pgls_test_utils::QueryWithCursorPosition;
    use pgls_text_size::TextRange;
    use sqlx::{Executor, PgPool};

    use crate::{
        CompletionItemKind, complete,
        test_helper::{get_test_deps, get_test_params},
    };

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
}
