use std::collections::HashSet;

use pgls_catalog::{Snapshot, Table};
use pgls_tokenizer::NamePosition;
use pgls_treesitter::{DerivedRelationMatch, TreeSitterQueriesExecutor, TreesitterContext};

use crate::{
    CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    item::CompletionItemKind,
    providers::ItemText,
    providers::helper::get_range_to_replace,
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

use super::helper::{Qualifier, with_schema_or_alias};

/// The CTEs that the FROM item under the cursor can name, each as a table without a schema. Where
/// several have the same name, the one of the innermost query. Empty if the cursor isn't on an
/// unqualified name after FROM or JOIN.
///
/// Cost: a query over the tree of the statement, on such a name only.
pub(crate) fn visible_ctes(ctx: &TreesitterContext) -> Vec<Table> {
    let is_from_item = ["from", "update_from", "join"].iter().any(|clause| {
        ctx.history_ends_with(&[clause, "relation", "table_reference", "any_identifier"])
    });
    if !is_from_item || ctx.has_any_qualifier() {
        return Vec::new();
    }

    // The scope of a name isn't the innermost statement, but all around it.
    let mut executor = TreeSitterQueriesExecutor::new(ctx.tree.root_node(), ctx.text);
    executor.add_query_results::<DerivedRelationMatch>();
    let mut ctes: Vec<Table> = executor
        .get_iter(None)
        .filter_map(|result| result.try_into().ok())
        .filter(|relation: &&DerivedRelationMatch| relation.is_cte_visible_at(ctx.position))
        .map(|cte| Table {
            name: cte.get_name(ctx.text),
            ..Default::default()
        })
        .collect();
    // They are in the order of the text, so an inner WITH clause comes after the outer ones.
    let mut seen = HashSet::new();
    ctes.reverse();
    ctes.retain(|cte| !cte.name.is_empty() && seen.insert(cte.name.clone()));
    ctes
}

/// Offers the tables of the database, and `ctes`, see [`visible_ctes`].
pub(crate) fn complete_tables<'a>(
    snapshot: &'a Snapshot,
    ctes: &'a [Table],
    builder: &mut CompletionBuilder<'a>,
) {
    for cte in ctes {
        let relevance = CompletionRelevanceData::Table(cte);
        builder.add_item(PossibleCompletionItem {
            label: cte.name.as_str().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new("CTE"),
            kind: CompletionItemKind::Table,
            detail: None,
            completion_text: ItemText::Table(cte),
        });
    }

    // A CTE hides the table that its name would be without it.
    let hidden: HashSet<&str> = ctes.iter().map(|cte| cte.name.as_str()).collect();
    let available_tables = snapshot
        .tables
        .iter()
        .filter(|table| table.schema != "public" || !hidden.contains(table.name.as_str()));

    for table in available_tables {
        let relevance = CompletionRelevanceData::Table(table);

        let detail: Option<&str> = match table.table_kind {
            pgls_catalog::TableKind::Ordinary
            | pgls_catalog::TableKind::Partitioned
            | pgls_catalog::TableKind::Unknown => None,
            pgls_catalog::TableKind::View => Some("View"),
            pgls_catalog::TableKind::MaterializedView => Some("MView"),
        };

        let item = PossibleCompletionItem {
            label: table.name.as_str().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(table.schema.as_str()),
            kind: CompletionItemKind::Table,
            detail: detail.map(Into::into),
            completion_text: ItemText::Table(table),
        };

        builder.add_item(item);
    }
}

pub(super) fn get_completion_text(ctx: &TreesitterContext, table: &Table) -> CompletionText {
    let text = with_schema_or_alias(
        ctx,
        table.name.as_str(),
        // A CTE has no schema.
        Some(table.schema.as_str())
            .filter(|schema| !schema.is_empty())
            .map(Qualifier::Schema),
        NamePosition::ColId,
    );

    let range = get_range_to_replace(ctx);

    CompletionText {
        text,
        range,
        is_snippet: false,
    }
}

#[cfg(test)]
mod tests {

    use pgls_text_size::TextRange;
    use sqlx::{Executor, PgPool};

    use crate::{
        CompletionItem, CompletionItemKind, complete,
        test_helper::{
            CompletionAssertion, TestCompletionsCase, TestCompletionsSuite,
            assert_complete_results, get_test_deps, get_test_params,
        },
    };

    use pgls_test_utils::QueryWithCursorPosition;

    #[pgls_test_utils::db_test]
    async fn autocompletes_table_alphanumerically(pool: PgPool) {
        let setup = r#"
            create table addresses (
                id serial primary key
            );

            create table users (
                id serial primary key
            );

            create table emails (
                id serial primary key
            );
        "#;

        pool.execute(setup).await.unwrap();

        let test_cases = vec![
            (
                format!(
                    "select * from u{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "users",
            ),
            (
                format!(
                    "select * from e{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "emails",
            ),
            (
                format!(
                    "select * from a{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "addresses",
            ),
        ];

        for (query, expected_label) in test_cases {
            let (tree, cache) = get_test_deps(None, query.as_str().into(), &pool).await;
            let params = get_test_params(&tree, &cache, query.as_str().into());
            let items = complete(params);

            assert!(!items.is_empty());

            let best_match = &items[0];

            assert_eq!(
                best_match.label, expected_label,
                "Does not return the expected table to autocomplete: {}",
                best_match.label
            )
        }
    }

    #[pgls_test_utils::db_test]
    async fn autocompletes_table_with_schema(pool: PgPool) {
        let setup = r#"
            create schema customer_support;
            create schema private;

            create table private.user_z (
                id serial primary key,
                name text,
                password text
            );

            create table customer_support.user_y (
                id serial primary key,
                request text,
                send_at timestamp with time zone
            );
        "#;

        pool.execute(setup).await.unwrap();

        let test_cases = vec![
            (
                format!(
                    "select * from u{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "user_y",
            ), // user_y is preferred alphanumerically
            (
                format!(
                    "select * from private.u{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "user_z",
            ),
            (
                format!(
                    "select * from customer_support.u{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                "user_y",
            ),
        ];

        for (query, expected_label) in test_cases {
            let (tree, cache) = get_test_deps(None, query.as_str().into(), &pool).await;
            let params = get_test_params(&tree, &cache, query.as_str().into());
            let items = complete(params);

            assert!(!items.is_empty());

            let best_match = &items[0];

            assert_eq!(
                best_match.label, expected_label,
                "Does not return the expected table to autocomplete: {}",
                best_match.label
            )
        }
    }

    #[pgls_test_utils::db_test]
    async fn prefers_table_in_from_clause(pool: PgPool) {
        let setup = r#"
          create table coos (
            id serial primary key,
            name text
          );

          create or replace function cool()
          returns trigger
          language plpgsql
          security invoker
          as $$
          begin
            raise exception 'dont matter';
          end;
          $$;
        "#;

        let query = format!(
            r#"select * from coo{}"#,
            QueryWithCursorPosition::cursor_marker()
        );

        let (tree, cache) = get_test_deps(Some(setup), query.as_str().into(), &pool).await;
        let params = get_test_params(&tree, &cache, query.as_str().into());
        let items = complete(params);

        let CompletionItem { label, kind, .. } = items
            .into_iter()
            .next()
            .expect("Should return at least one completion item");

        assert_eq!(label, "coos");
        assert_eq!(kind, CompletionItemKind::Table);
    }

    #[pgls_test_utils::db_test]
    async fn ranks_the_history_tables_of_migration_tools_low(pool: PgPool) {
        let setup = r#"
          create table goose_db_version (id serial primary key, version_id bigint);
          create table goose_feathers_and_eggs (id serial primary key);
        "#;

        let query = format!(
            r#"select * from goose{}"#,
            QueryWithCursorPosition::cursor_marker()
        );

        let (tree, cache) = get_test_deps(Some(setup), query.as_str().into(), &pool).await;
        let params = get_test_params(&tree, &cache, query.as_str().into());
        let labels: Vec<String> = complete(params)
            .into_iter()
            .map(|item| item.label)
            .collect();

        let position = |label: &str| labels.iter().position(|l| l == label);
        // goose's table matches as well as the other one, and is shorter, but comes after it.
        assert!(
            position("goose_feathers_and_eggs") < position("goose_db_version"),
            "{labels:?}"
        );
        assert!(position("goose_db_version").is_some(), "{labels:?}");
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_update(pool: PgPool) {
        let setup = r#"
          create table coos (
            id serial primary key,
            name text
          );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("update public.coos set name = 'cool' where id = 5;"),
            )
            .snapshot("suggests_tables_in_update")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_inherits_and_references(pool: PgPool) {
        pool.execute("create table public.parents (id int primary key);")
            .await
            .unwrap();

        for sql in [
            "create table t (a int) inherits ({})",
            "create table t (a int) inherits (parents, {})",
            "create table t (a int references {})",
            "create table t (a int, foreign key (a) references {})",
        ] {
            let query = sql.replace("{}", &QueryWithCursorPosition::cursor_marker().to_string());
            assert_complete_results(
                query.as_str(),
                vec![CompletionAssertion::LabelAndKind(
                    "parents".into(),
                    CompletionItemKind::Table,
                )],
                None,
                &pool,
            )
            .await;
        }
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_delete(pool: PgPool) {
        let setup = r#"
          create table coos (
            id serial primary key,
            name text
          );
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!("delete {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![
                CompletionAssertion::LabelAndKind("from".into(), CompletionItemKind::Keyword),
                CompletionAssertion::KindNotExists(CompletionItemKind::Table),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!("delete from {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![CompletionAssertion::LabelAndKind(
                "coos".into(),
                CompletionItemKind::Table,
            )],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "delete from public.{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![CompletionAssertion::Label("coos".into())],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "delete from public.coos where {}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::Label("id".into()),
                CompletionAssertion::Label("name".into()),
            ],
            None,
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_join(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );

            create table auth.posts (
                pid serial primary key,
                user_id int not null references auth.users(uid),
                title text not null,
                content text,
                created_at timestamp default now()
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement("select * from auth.users u <sql>")
                    .type_sql("join"),
            )
            .snapshot("suggests_tables_in_join")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_drop_statements(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );

            create table auth.posts (
                pid serial primary key,
                user_id int not null references auth.users(uid),
                title text not null,
                content text,
                created_at timestamp default now()
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(TestCompletionsCase::new().type_sql("drop table if exists auth.posts"))
            .snapshot("suggests_tables_in_drop_statements")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_alter_statements(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );

            create table auth.posts (
                pid serial primary key,
                user_id int not null references auth.users(uid),
                title text not null,
                content text,
                created_at timestamp default now()
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(TestCompletionsCase::new().type_sql("alter table if exists auth.posts"))
            .snapshot("suggests_tables_in_alter_statements")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_tables_in_insert_into(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!("insert into {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![
                CompletionAssertion::LabelAndKind("auth".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind("users".into(), CompletionItemKind::Table),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                "insert into auth.{}",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![CompletionAssertion::LabelAndKind(
                "users".into(),
                CompletionItemKind::Table,
            )],
            None,
            &pool,
        )
        .await;

        // works with complete statement.
        assert_complete_results(
            format!(
                "insert into {} (name, email) values ('jules', 'a@b.com');",
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::LabelAndKind("auth".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind("users".into(), CompletionItemKind::Table),
            ],
            None,
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn after_quoted_schemas(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );

            create table auth.posts (
                pid serial primary key,
                user_id int not null references auth.users(uid),
                title text not null,
                content text,
                created_at timestamp default now()
            );
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!(
                r#"select * from "auth".{}"#,
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::CompletionTextAndRange(
                    "posts".into(),
                    TextRange::new(21.into(), 21.into()),
                ),
                CompletionAssertion::CompletionTextAndRange(
                    "users".into(),
                    TextRange::new(21.into(), 21.into()),
                ),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                r#"select * from "auth"."{}""#,
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::CompletionTextAndRange(
                    "posts".into(),
                    TextRange::new(22.into(), 22.into()),
                ),
                CompletionAssertion::CompletionTextAndRange(
                    "users".into(),
                    TextRange::new(22.into(), 22.into()),
                ),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                r#"select * from "auth"."{}"#,
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::CompletionTextAndRange(
                    r#"posts""#.into(),
                    TextRange::new(22.into(), 22.into()),
                ),
                CompletionAssertion::CompletionTextAndRange(
                    r#"users""#.into(),
                    TextRange::new(22.into(), 22.into()),
                ),
            ],
            None,
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_tables_in_policies(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table auth.users (
                uid serial primary key,
                name text not null,
                email text unique not null
            );

            create table auth.posts (
                pid serial primary key,
                user_id int not null references auth.users(uid),
                title text not null,
                content text,
                created_at timestamp default now()
            );
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!(
                r#"create policy "my cool pol" on {}"#,
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::LabelAndKind("auth".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind(
                    "information_schema".into(),
                    CompletionItemKind::Schema,
                ),
                CompletionAssertion::LabelAndKind("pg_catalog".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind("pg_toast".into(), CompletionItemKind::Schema),
                CompletionAssertion::LabelAndKind("public".into(), CompletionItemKind::Schema),
            ],
            None,
            &pool,
        )
        .await;

        assert_complete_results(
            format!(
                r#"create policy "my cool pol" on auth.{}"#,
                QueryWithCursorPosition::cursor_marker()
            )
            .as_str(),
            vec![
                CompletionAssertion::LabelAndKind("posts".into(), CompletionItemKind::Table),
                CompletionAssertion::LabelAndKind("users".into(), CompletionItemKind::Table),
            ],
            None,
            &pool,
        )
        .await;
    }

    /// The CTEs offered in FROM and JOIN are those that Postgres finds there: each candidate is put
    /// into the statement, and the database says whether it's valid.
    #[pgls_test_utils::db_test]
    async fn completes_the_ctes_in_scope(pool: PgPool) {
        let setup = r#"
            create table t (x int);
            create table grün (x int);
        "#;
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker().to_string();

        for sql in [
            "with a1 as (select 1 x) select * from {}",
            "with a1 as (select 1 x), a2 as (select 2 x) select * from t join {} on true",
            "with a1 as (select 1 x), a2 as (select 2 x) select * from t left join {} j using (x)",
            "with a1 as (select 1 x) select '😀', * from t, {}",
            // Only the CTEs before it, and with RECURSIVE all.
            "with a1 as (select 1 x), a2 as (select * from {}), a3 as (select 3 x) select 1",
            "with recursive a1 as (select 1 x), a2 as (select * from {}), a3 as (select 3 x) select 1",
            // Itself only after its UNION.
            "with recursive a1 as (select 1 x union all select x from {}) select 1",
            "with recursive a1 as (select x from {} union all select 1 x) select 1",
            "with a1 as (select 1 x union all select x from {}) select 1",
            // Queries in queries.
            "with a1 as (select 1 x) select * from (with a2 as (select 2 x) select * from {}) s",
            "select * from (with a2 as (select 2 x) select * from t) s, {}",
            "with a1 as (select 1 x) select (select x from {} limit 1)",
            "with a1 as (with a2 as (select 2 x) select * from {}), a3 as (select 3 x) select 1",
            "with a1 as (with a2 as (select 2 x) select * from t) select * from {}",
            "with a1 as (select 1 x) select 1 where exists (select 1 from {})",
            // Only what returns rows.
            "with a1 as (delete from t), a2 as (delete from t returning x) select * from {}",
            "with a1 as (insert into t values (1)), a2 as (insert into t values (1) returning x) \
             select * from {}",
            "with a1 as (update t set x = 1), a2 as (update t set x = 1 returning x) \
             select * from {}",
            // Statements that aren't a SELECT.
            "with a1 as (select 1 x) insert into t select x from {}",
            "with a1 as (select 1 x) update t set x = 1 from {}",
            "with a1 as (select 1 x) select x from t union select x from {}",
        ] {
            for name in ["a1", "a2", "a3"] {
                if !sql.contains(&format!("{name} as")) {
                    continue;
                }
                let valid = pool
                    .execute(sqlx::AssertSqlSafe(format!(
                        "explain {}",
                        sql.replace("{}", name)
                    )))
                    .await
                    .is_ok();
                for typed in ["", "a"] {
                    let query = sql.replace("{}", &format!("{typed}{cursor}"));
                    let items = items_at(&query, &pool).await;
                    let offered = items
                        .iter()
                        .find(|item| item.label == name && item.description == "CTE");
                    assert_eq!(offered.is_some(), valid, "{name} in {sql}: {items:?}");
                    if let Some(item) = offered {
                        let edit = item.completion_text.as_ref().unwrap();
                        let start = sql.find("{}").unwrap() as u32;
                        assert_eq!(edit.text, name);
                        assert_eq!(
                            edit.range,
                            TextRange::at(start.into(), pgls_text_size::TextSize::of(typed))
                        );
                    }
                }
            }
        }
    }

    /// A CTE is what its name means, also if a table has it. A name that needs quotes gets them.
    #[pgls_test_utils::db_test]
    async fn a_cte_hides_the_table_of_its_name(pool: PgPool) {
        let setup = r#"
            create schema app;
            create table orders (id int);
            create table app.orders (id int);
        "#;
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();
        let offered = |items: Vec<CompletionItem>, name: &str| {
            let mut offered: Vec<(String, String)> = items
                .into_iter()
                .filter(|item| item.label == name && item.kind == CompletionItemKind::Table)
                .map(|item| (item.description, item.completion_text.unwrap().text))
                .collect();
            offered.sort();
            offered
        };
        let pair = |description: &str, text: &str| (description.to_owned(), text.to_owned());

        let items = items_at(
            &format!("with orders as (select 1 x) select * from ord{cursor}"),
            &pool,
        )
        .await;
        assert_eq!(
            offered(items, "orders"),
            [pair("CTE", "orders"), pair("app", "app.orders")]
        );
        // Its schema tells the table from the CTE, and so does a place that takes no CTE.
        for sql in [
            format!("with orders as (select 1 x) select * from public.ord{cursor}"),
            format!("with orders as (select 1 x) update ord{cursor} set id = 1"),
            format!("with orders as (select 1 x) delete from ord{cursor}"),
            format!("with orders as (select 1 x) insert into ord{cursor} values (1)"),
        ] {
            let items = items_at(&sql, &pool).await;
            assert!(items.iter().all(|item| item.description != "CTE"), "{sql}");
            assert!(
                offered(items, "orders").contains(&pair("public", "orders")),
                "{sql}"
            );
        }

        let items = items_at(
            &format!("with \"Größe 数😀\" as (select 1 x) select * from {cursor}"),
            &pool,
        )
        .await;
        assert_eq!(
            offered(items, "Größe 数😀"),
            [pair("CTE", "\"Größe 数😀\"")]
        );
        let items = items_at(
            &format!("with \"Größe\" as (select 1 x) select * from \"Gr{cursor}"),
            &pool,
        )
        .await;
        assert_eq!(offered(items, "Größe"), [pair("CTE", "Größe\"")]);
    }

    /// The items at the cursor of `query`.
    async fn items_at(query: &str, pool: &PgPool) -> Vec<CompletionItem> {
        let (tree, snapshot) = get_test_deps(None, query.into(), pool).await;
        complete(get_test_params(&tree, &snapshot, query.into()))
    }
}
