use pgls_catalog::Snapshot;
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

use super::helper::{get_range_to_replace, with_schema_or_alias};

pub(crate) fn complete_policies<'a>(
    ctx: &TreesitterContext<'a>,
    snapshot: &'a Snapshot,
    builder: &mut CompletionBuilder<'a>,
) {
    let available_policies = &snapshot.policies;

    for pol in available_policies {
        // A policy name is a `name`, which is a `ColId`.
        let text = with_schema_or_alias(ctx, &pol.name, None, NamePosition::ColId);

        let relevance = CompletionRelevanceData::Policy(pol);

        let range = get_range_to_replace(ctx);

        let item = PossibleCompletionItem {
            label: pol.name.clone().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(pol.table_name.to_string()),
            kind: CompletionItemKind::Policy,
            completion_text: ItemText::Ready(CompletionText {
                text,
                range,
                is_snippet: false,
            }),
            detail: None,
        };

        builder.add_item(item);
    }
}

#[cfg(test)]
mod tests {
    use sqlx::{Executor, PgPool};

    use crate::test_helper::{CompletionAssertion, assert_complete_results};
    use pgls_test_utils::QueryWithCursorPosition;

    #[pgls_test_utils::db_test]
    async fn completes_within_quotation_marks(pool: PgPool) {
        let setup = r#"
            create schema private;

            create table private.users (
                id serial primary key,
                email text
            );

            create policy "read for public users disallowed" on private.users
                as restrictive
                for select
                to public
                using (false);

            create policy "write for public users allowed" on private.users
                as restrictive
                for insert
                to public
                with check (true);
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!(
                "alter policy \"{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::Label("read for public users disallowed".into()),
                CompletionAssertion::Label("write for public users allowed".into()),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "alter policy \"{}\" on private.users;",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::Label("read for public users disallowed".into()),
                CompletionAssertion::Label("write for public users allowed".into()),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "alter policy \"w{}\" on private.users;",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![CompletionAssertion::Label(
                "write for public users allowed".into(),
            )],
            None,
            &pool,
        )
        .await;
    }

    /// Long names are offered in full, also once the typed text is longer than 35 characters,
    /// and two names that share their first 35 characters are two items.
    #[pgls_test_utils::db_test]
    async fn completes_long_policy_names(pool: PgPool) {
        let setup = r#"
            create table public.users (id serial primary key);

            create policy "users can read the rows of their own organisation" on public.users
                for select using (true);

            create policy "users can read the rows of their own team only" on public.users
                for select using (true);
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!(
                "alter policy \"{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::Label(
                    "users can read the rows of their own organisation".into(),
                ),
                CompletionAssertion::Label("users can read the rows of their own team only".into()),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "alter policy \"users can read the rows of their own t{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![CompletionAssertion::Label(
                "users can read the rows of their own team only".into(),
            )],
            None,
            &pool,
        )
        .await;
    }
}
