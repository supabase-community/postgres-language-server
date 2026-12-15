use super::helper::{get_range_to_replace, with_schema_or_alias};
use crate::{
    CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};
use pgls_catalog::Snapshot;
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

pub(crate) fn complete_schemas<'a>(
    ctx: &'a TreesitterContext,
    snapshot: &'a Snapshot,
    builder: &mut CompletionBuilder<'a>,
) {
    let available_schemas = &snapshot.schemas;

    for schema in available_schemas {
        let relevance = CompletionRelevanceData::Schema(schema);

        let item = PossibleCompletionItem {
            label: schema.name.clone().into(),
            description: Description::new("Schema"),
            kind: crate::CompletionItemKind::Schema,
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            detail: None,
            completion_text: ItemText::Ready(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                text: with_schema_or_alias(ctx, schema.name.as_str(), None, NamePosition::ColId),
            }),
        };

        builder.add_item(item);
    }
}

#[cfg(test)]
mod tests {

    use sqlx::{Executor, PgPool};

    use crate::{
        CompletionItemKind,
        test_helper::{CompletionAssertion, assert_complete_results},
    };

    use pgls_test_utils::QueryWithCursorPosition;

    #[pgls_test_utils::db_test]
    async fn autocompletes_schemas(pool: PgPool) {
        let setup = r#"
            create schema private;
            create schema auth;
            create schema internal;

            -- add a table to compete against schemas
            create table users (
                id serial primary key,
                name text,
                password text
            );
        "#;

        assert_complete_results(
            format!("select * from {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![
                // users table still preferred over schemas
                CompletionAssertion::LabelAndKind("users".to_string(), CompletionItemKind::Table),
                CompletionAssertion::LabelAndKind("auth".to_string(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind(
                    "internal".to_string(),
                    CompletionItemKind::Schema,
                ),
                CompletionAssertion::LabelAndKind(
                    "private".to_string(),
                    CompletionItemKind::Schema,
                ),
                // system schemas have lowest preference
                CompletionAssertion::LabelAndKind(
                    "information_schema".to_string(),
                    CompletionItemKind::Schema,
                ),
                CompletionAssertion::LabelAndKind(
                    "pg_catalog".to_string(),
                    CompletionItemKind::Schema,
                ),
                CompletionAssertion::LabelAndKind(
                    "pg_toast".to_string(),
                    CompletionItemKind::Schema,
                ),
            ],
            Some(setup),
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_and_schemas_with_matching_keys(pool: PgPool) {
        let setup = r#"
            create schema ultimate;

            -- add a table to compete against schemas
            create table users (
                id serial primary key,
                name text,
                password text
            );
        "#;

        assert_complete_results(
            format!(
                "select * from u{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::LabelAndKind("ultimate".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind("users".into(), CompletionItemKind::Table),
            ],
            Some(setup),
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_schemas_in_alter_default_privileges(pool: PgPool) {
        pool.execute("create schema private;").await.unwrap();

        for query in [
            "alter default privileges in schema {}",
            "alter default privileges for role owner in schema public, {}",
        ] {
            assert_complete_results(
                query
                    .replace(
                        "{}",
                        &format!("pri{}", QueryWithCursorPosition::cursor_marker()),
                    )
                    .as_str(),
                vec![CompletionAssertion::LabelAndKind(
                    "private".into(),
                    CompletionItemKind::Schema,
                )],
                None,
                &pool,
            )
            .await;
        }
    }
}
