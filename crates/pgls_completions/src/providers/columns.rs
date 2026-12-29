use pgls_catalog::{Catalog, Column, ColumnClassKind, ProcKind, Snapshot, typing::Type};
use pgls_query::{Identifier, NodeEnum, NodeRef, protobuf};
use pgls_resolve::FunctionContext;
use pgls_tokenizer::NamePosition;
use pgls_treesitter::{
    DerivedRelationMatch, TreeSitterQueriesExecutor, TreesitterContext, WrappingClause,
};

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
    providers::helper::get_range_to_replace,
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

use super::helper::{Qualifier, with_schema_or_alias};

/// The most CTEs and subqueries of a statement whose columns are offered. Each is parsed and
/// resolved on its own, after the CTEs before it.
const DERIVED_RELATIONS_MAX: usize = 32;

pub(crate) fn complete_columns<'a>(
    snapshot: &'a Snapshot,
    derived: &'a DerivedColumns,
    builder: &mut CompletionBuilder<'a>,
) {
    for col in snapshot.columns.iter().chain(&derived.columns) {
        let relevance = CompletionRelevanceData::Column(col);
        let filter = CompletionFilter::from(relevance.clone());
        // Most candidates are filtered out: skip building their text.
        if !builder.is_relevant(&filter) {
            continue;
        }

        let item = PossibleCompletionItem {
            label: col.name.as_str().into(),
            score: CompletionScore::from(relevance.clone()),
            filter,
            description: if col.table_name.is_empty() {
                Description::new("output column")
            } else if col.schema_name.is_empty() {
                Description::new(col.table_name.as_str())
            } else {
                Description::joined(&col.schema_name, ".", &col.table_name)
            },
            kind: CompletionItemKind::Column,
            completion_text: ItemText::Column(col),
            detail: col.type_name.as_deref().map(Into::into),
        };

        builder.add_relevant_item(item);
    }
}

/// The columns of the CTEs and of the subqueries in FROM of the statement, which aren't in the
/// snapshot, and the fields of the record of a PL/pgSQL function before the cursor. Each is a
/// column of a relation without a schema, named like the CTE, the alias of the subquery or the
/// record, so that it is filtered and ranked like the columns of the snapshot. The fields of
/// `label.record` have the label as their schema. In ORDER BY and GROUP BY, also the output columns
/// of the query, which have no relation, see [`output_columns`].
pub(crate) struct DerivedColumns {
    columns: Vec<Column>,
}

impl DerivedColumns {
    /// Resolves the query of each CTE and subquery against `catalog`, like hover does, with the
    /// parameters of `function` in scope in a SQL function body, and looks up the row type of the
    /// record that the qualifier at the cursor names in a PL/pgSQL function, see
    /// [`FunctionContext::plpgsql_record_type`]. Without a catalog, there are none.
    ///
    /// Cost: a parse and a resolution of each CTE and subquery of the statement, up to
    /// [`DERIVED_RELATIONS_MAX`], with the CTEs before it, and after a qualifier in a PL/pgSQL
    /// function, the lookup of the record.
    pub(crate) fn new(
        ctx: &TreesitterContext,
        snapshot: &Snapshot,
        catalog: Option<&Catalog>,
        search_path: &[String],
        function: Option<&FunctionContext>,
    ) -> Self {
        let mut columns = output_columns(ctx, snapshot, catalog, search_path, function);
        let Some(catalog) = catalog else {
            return Self { columns };
        };

        if let (Some(function), Some(record)) = (function, ctx.tail_qualifier_sanitized()) {
            let label = ctx.head_qualifier_sanitized();
            let names: Vec<&str> = label.iter().chain([&record]).map(String::as_str).collect();
            let fields = function
                .plpgsql_record_type(&names, catalog, search_path)
                .and_then(|row| row.attributes)
                .unwrap_or_default();
            columns.extend(fields.into_iter().zip(1..).map(|(field, number)| {
                Self::column(
                    field.name,
                    record.clone(),
                    label.clone(),
                    number,
                    field.type_name,
                )
            }));
        }

        let mut executor = TreeSitterQueriesExecutor::new(ctx.tree.root_node(), ctx.text);
        executor.add_query_results::<DerivedRelationMatch>();
        let relations: Vec<&DerivedRelationMatch> = executor
            .get_iter(ctx.wrapping_statement_range.as_ref())
            .filter_map(|result| result.try_into().ok())
            .collect();
        if relations.len() > DERIVED_RELATIONS_MAX {
            tracing::debug!(
                count = relations.len(),
                "Offering the columns of the first {DERIVED_RELATIONS_MAX} CTEs and subqueries."
            );
        }

        for relation in relations.into_iter().take(DERIVED_RELATIONS_MAX) {
            let Some(root) = relation
                .columns_query(ctx.text, ctx.position)
                .and_then(|sql| pgls_query::parse(&sql).ok())
                .and_then(|parsed| parsed.into_root())
            else {
                continue;
            };
            let query = protobuf::Node { node: Some(root) };
            let Some(output) = pgls_resolve::query_columns(&query, catalog, search_path, function)
            else {
                continue;
            };
            let table_name = relation.get_name(ctx.text);
            columns.extend(output.into_iter().zip(1..).map(|(column, number)| {
                let type_name = match &column.ty {
                    Some(Type::Named(id)) => {
                        catalog.type_by_id(id).found().map(|info| info.name.clone())
                    }
                    _ => None,
                };
                Self::column(column.name, table_name.clone(), None, number, type_name)
            }));
        }

        Self { columns }
    }

    /// The column `name` of the relation `table_name` in the schema `schema_name`, if any.
    /// Completions read the names, the type name and whether it is a primary key.
    fn column(
        name: String,
        table_name: String,
        schema_name: Option<String>,
        number: i64,
        type_name: Option<String>,
    ) -> Column {
        Column {
            name,
            table_name,
            table_oid: 0,
            class_kind: ColumnClassKind::Unknown,
            number,
            schema_name: schema_name.unwrap_or_default(),
            type_id: 0,
            type_name,
            is_nullable: true,
            is_primary_key: false,
            is_unique: false,
            default_expr: None,
            generated: Default::default(),
            identity: Default::default(),
            varchar_length: None,
            comment: None,
        }
    }
}

/// The output columns that a whole item of ORDER BY or GROUP BY at the cursor can name, like `n` in
/// `select count(*) as n from t order by n`, see [`findTargetlistEntrySQL92`]: those with an alias,
/// since the others are columns of FROM. GROUP BY takes none that aggregates or uses a window. In
/// ORDER BY of a set operation, all of its first query, which is all that it takes. Empty anywhere
/// else, and if the query before the clause doesn't parse.
///
/// Cost: a parse of the query up to the clause, and for a set operation, its resolution.
///
/// [`findTargetlistEntrySQL92`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2006
fn output_columns(
    ctx: &TreesitterContext,
    snapshot: &Snapshot,
    catalog: Option<&Catalog>,
    search_path: &[String],
    function: Option<&FunctionContext>,
) -> Vec<Column> {
    let Some(query) = ctx.is_sort_item().then(|| ctx.sorted_query()).flatten() else {
        return Vec::new();
    };
    let output = |name: String, number, type_name| {
        DerivedColumns::column(name, String::new(), None, number, type_name)
    };
    let parse = |sql: &str| pgls_query::parse(sql).ok()?.into_root();

    if ctx.sorts_set_operation()
        && let Some(catalog) = catalog
    {
        let query = match ctx.with_clause() {
            Some(with) => parse(&format!("{with} {query}")),
            None => parse(query),
        };
        let query = protobuf::Node { node: query };
        return pgls_resolve::query_columns(&query, catalog, search_path, function)
            .unwrap_or_default()
            .into_iter()
            .zip(1..)
            .map(|(column, number)| output(column.name, number, None))
            .collect();
    }

    let Some(NodeEnum::SelectStmt(select)) = parse(query) else {
        return Vec::new();
    };
    let is_grouped = ctx.wrapping_clause_type == Some(WrappingClause::GroupBy);
    select
        .leftmost()
        .into_iter()
        .flat_map(|select| &select.target_list)
        .zip(1..)
        .filter_map(|(target, number)| {
            let Some(NodeEnum::ResTarget(target)) = target.node.as_ref() else {
                return None;
            };
            let value = target.val.as_deref()?.node.as_ref()?;
            if target.name.is_empty() || (is_grouped && aggregates(value, snapshot)) {
                return None;
            }
            Some(output(target.name.clone(), number, None))
        })
        .collect()
}

/// Whether `value` calls an aggregate or a window function. One in a subquery doesn't count.
fn aggregates(value: &NodeEnum, snapshot: &Snapshot) -> bool {
    let nodes = value.nodes();
    let has_subquery = nodes.iter().any(|node| matches!(node, NodeRef::SubLink(_)));
    !has_subquery
        && nodes.iter().any(|node| {
            let NodeRef::FuncCall(call) = node else {
                return false;
            };
            let name = call.funcname.last().and_then(|name| name.string_value());
            call.over.is_some()
                || snapshot.functions.iter().any(|function| {
                    Some(function.name.as_str()) == name
                        && matches!(function.kind, ProcKind::Aggregate | ProcKind::Window)
                })
        })
}

pub(super) fn get_completion_text(ctx: &TreesitterContext, col: &Column) -> CompletionText {
    // A `column_identifier` is a column name that can't be qualified, like the target of
    // `SET col = ...` or a column of an INSERT column list. The alias is a name, which is quoted
    // again if needed.
    let alias = (ctx.node_under_cursor.kind() != "column_identifier")
        .then(|| ctx.get_used_alias_for_table(&col.schema_name, &col.table_name))
        .flatten()
        .map(|alias| Identifier::new(&alias).name());

    let with_schema_or_alias = with_schema_or_alias(
        ctx,
        col.name.as_str(),
        alias.as_deref().map(Qualifier::Alias),
        NamePosition::ColId,
    );

    let range = get_range_to_replace(ctx);

    CompletionText {
        is_snippet: false,
        range,
        text: with_schema_or_alias,
    }
}

#[cfg(test)]
mod tests {

    use pgls_test_utils::QueryWithCursorPosition;
    use sqlx::{Executor, PgPool};

    use crate::{
        CompletionItemKind, complete,
        test_helper::{
            CompletionAssertion, TestCompletionsCase, TestCompletionsSuite,
            assert_complete_results, get_test_deps, get_test_params,
        },
    };

    /// The items at the cursor of `query`, with the catalog of `snapshot`.
    fn items_at(query: &str, snapshot: &pgls_catalog::Snapshot) -> Vec<crate::CompletionItem> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();
        let input = QueryWithCursorPosition::from(query);
        let tree = parser.parse(input.to_string(), None).unwrap();
        let catalog = pgls_catalog::Catalog::from_snapshot(snapshot.clone());
        let mut params = get_test_params(&tree, snapshot, input);
        let search_path = ["public".to_owned()];
        params.catalog = Some(&catalog);
        params.search_path = &search_path;
        complete(params)
    }

    /// ORDER BY and GROUP BY offer the columns that Postgres takes there: each candidate is put
    /// into the statement, and the database says whether it's valid.
    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_order_by_and_group_by(pool: PgPool) {
        let setup = r#"
            create table t (ca int, größe int);
            create table u (cc int, cd int);
        "#;
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker().to_string();
        let snapshot = pgls_catalog::Snapshot::load(&pool).await.unwrap();
        let mut wrong = Vec::new();

        for sql in [
            "select ca from t order by {}",
            "select ca as xa from t order by {}",
            "select '😀', ca as xa from t order by größe, {}",
            "select ca as xa from t order by größe desc nulls last, {}",
            "select ca as xa from t order by {} desc",
            "select ca as xa from t order by {} limit 1",
            "select ca as xa from t order by abs({})",
            "select ca as xa from t join u on ca = cc order by {}",
            "select distinct on (ca) ca as xa from t order by ca, {}",
            "select count(*) as xn from t order by {}",
            // The names of the first query, and nothing else.
            "select ca as xa from t union select cc from u order by {}",
            "select ca from t union all select cc from u order by {}",
            "select * from t intersect select * from u order by {}",
            "with r as (select ca as xr from t) select xr from r except select cc from u order by {}",
            // Queries in queries.
            "select * from (select ca as xa from t order by {}) s",
            "select ca as xb from t where exists (select 1 as xa from t order by {})",
            "with r as (select ca as xr, cc from t, u) select ca as xa from t order by {}",
            "with r as (select ca as xr from t) select * from r order by {}",
            "with r as (select ca as xa from t order by {}) select 1",
            "select s.xs from (select ca as xs from t) s order by {}",
            "insert into u (cc) select ca as xa from t order by {}",
            // Inside an expression, no output columns.
            "select ca as xa from t order by row_number() over (order by {})",
            "select 1 as xa, count(*) as xn from t group by {}",
            "select 1 as xa from t group by größe, {}",
            "select 1 as xa from t group by {} having true",
            "select 1 as xa from t group by abs({})",
            "select 1 as xa, row_number() over () as xn from t group by {}",
            "select 1 as xa, (select count(*) from u) as xc from t group by {}",
            "select 1 as xb from u union select 1 as xa from t group by {}",
            // These offered columns before.
            "select ca as xa, row_number() over (partition by {}) from t",
            "select ca as xa, row_number() over (order by {}) from t",
            "select array_agg(ca order by {}) from t",
        ] {
            for name in [
                "ca", "größe", "cc", "cd", "xa", "xb", "xc", "xn", "xr", "xs",
            ] {
                let valid = pool
                    .execute(sqlx::AssertSqlSafe(format!(
                        "explain {}",
                        sql.replace("{}", name)
                    )))
                    .await
                    .map_or_else(
                        // The name is right, but the query has an aggregate and no GROUP BY yet.
                        |e| e.to_string().contains("must appear in the GROUP BY clause"),
                        |_| true,
                    );
                let typed: String = name.chars().take(1).collect();
                for typed in ["", typed.as_str()] {
                    let query = sql.replace("{}", &format!("{typed}{cursor}"));
                    let items = items_at(&query, &snapshot);
                    let offered = items
                        .iter()
                        .find(|item| item.label == name && item.kind == CompletionItemKind::Column);
                    if offered.is_some() != valid {
                        wrong.push(format!("{name} at `{typed}` in {sql}: valid is {valid}"));
                    }
                    if let Some(item) = offered {
                        let edit = item.completion_text.as_ref().unwrap();
                        let range = std::ops::Range::<usize>::from(edit.range);
                        let start = sql.find("{}").unwrap();
                        assert_eq!(range, start..start + typed.len(), "{name} in {sql}");
                        let mut text = sql.replace("{}", typed);
                        text.replace_range(range, &edit.text);
                        assert_eq!(text, sql.replace("{}", name));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The columns of FROM come first, then the output columns, then functions. GROUP BY takes no
    /// aggregates or window functions, and ORDER BY of a set operation no functions at all.
    #[pgls_test_utils::db_test]
    async fn ranks_the_items_of_order_by_and_group_by(pool: PgPool) {
        let setup = "create table t (count_a int, b int); create table count_t (z int);";
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();
        let snapshot = pgls_catalog::Snapshot::load(&pool).await.unwrap();
        let labels = |sql: String| -> Vec<(String, CompletionItemKind)> {
            items_at(&sql, &snapshot)
                .into_iter()
                .map(|item| (item.label, item.kind))
                .collect()
        };

        let items = labels(format!("select 1 as count_x from t order by {cursor}"));
        let first: Vec<&str> = items
            .iter()
            .take(3)
            .map(|(label, _)| label.as_str())
            .collect();
        assert_eq!(first, ["b", "count_a", "count_x"]);
        assert!(
            items
                .iter()
                .any(|(_, kind)| *kind == CompletionItemKind::Function)
        );

        let is_count = |(label, kind): &(String, CompletionItemKind)| {
            label == "count" && *kind == CompletionItemKind::Function
        };
        let is_row_number = |(label, _): &(String, CompletionItemKind)| label == "row_number";
        let order_by = labels(format!("select 1 from t order by coun{cursor}"));
        assert!(order_by.iter().any(is_count), "{order_by:?}");
        let order_by = labels(format!("select 1 from t order by row_n{cursor}"));
        assert!(order_by.iter().any(is_row_number), "{order_by:?}");
        let group_by = labels(format!("select 1 from t group by coun{cursor}"));
        assert!(!group_by.iter().any(is_count), "{group_by:?}");
        let group_by = labels(format!("select 1 from t group by row_n{cursor}"));
        assert!(!group_by.iter().any(is_row_number), "{group_by:?}");

        let union = labels(format!(
            "select 1 as count_x from t union select 1 order by coun{cursor}"
        ));
        assert_eq!(union, [("count_x".to_owned(), CompletionItemKind::Column)]);

        // After a qualifier, the columns of that relation.
        for sql in [
            format!("select 1 as count_x from t q order by q.{cursor}"),
            format!("select 1 as count_x from t q group by b, q.{cursor}"),
        ] {
            let mut items = labels(sql);
            items.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                items,
                [
                    ("b".to_owned(), CompletionItemKind::Column),
                    ("count_a".to_owned(), CompletionItemKind::Column)
                ]
            );
        }

        // Only the tables of FROM, and none as the type of a cast.
        let tables = |sql: String| -> Vec<String> {
            labels(sql)
                .into_iter()
                .filter(|(_, kind)| *kind == CompletionItemKind::Table)
                .map(|(label, _)| label)
                .collect()
        };
        assert_eq!(
            tables(format!("select 1 from count_t order by count_{cursor}")),
            ["count_t"]
        );
        for sql in [
            format!("select 1 from t order by count_{cursor}"),
            format!("select 1 from t group by count_{cursor}"),
            format!("select 1 from count_t order by z::count_{cursor}"),
            format!("select 1 from count_t group by z::count_{cursor}"),
        ] {
            assert_eq!(tables(sql.clone()), [""; 0], "{sql}");
        }

        // The columns of a query around the subquery are the same for each of its rows.
        let items = labels(format!(
            "select 1 from count_t where exists (select 1 from t order by {cursor})"
        ));
        assert!(!items.contains(&("z".to_owned(), CompletionItemKind::Column)));

        // After an item, its keywords and no column.
        let items = labels(format!("select 1 from t order by b a{cursor}"));
        assert!(items.contains(&("asc".to_owned(), CompletionItemKind::Keyword)));
        let items = labels(format!("select 1 from t order by b desc n{cursor}"));
        assert!(items.contains(&("nulls".to_owned(), CompletionItemKind::Keyword)));
        assert!(
            items
                .iter()
                .all(|(_, kind)| *kind == CompletionItemKind::Keyword)
        );
    }

    #[pgls_test_utils::db_test]
    async fn handles_nested_queries(pool: PgPool) {
        let setup = r#"
            create schema private;

            create table public.users (
                id serial primary key,
                name text
            );

            create table public.audio_books (
                id serial primary key,
                narrator text
            );

            create table private.audio_books (
                id serial primary key,
                narrator_id text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup)).with_case(
        TestCompletionsCase::new()
        .inside_static_statement(r#"
            select * from (
                <sql> from private.audio_books
            ) as subquery
            join public.users u
            on u.id = subquery.id;
            "#)
            .type_sql("select id, narrator_id<1>")
            .comment("Should prefer the one from private.audio_audiobooks, since the other tables are out of scope.")
        )
            .snapshot("handles_nested_queries")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn shows_multiple_columns_if_no_relation_specified(pool: PgPool) {
        let setup = r#"
            create schema private;

            create table public.users (
                id serial primary key,
                name text
            );

            create table public.audio_books (
                id serial primary key,
                narrator text
            );

            create table private.audio_books (
                id serial primary key,
                narrator_id text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("select narrator_id<1>")
                    .comment("Should suggest all columns with n first"),
            )
            .snapshot("shows_multiple_columns_if_no_relation_specified")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_relevant_columns_without_letters(pool: PgPool) {
        let setup = r#"
            create table users (
                id serial primary key,
                name text,
                address text,
                email text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(TestCompletionsCase::new().type_sql("select name from users"))
            .snapshot("suggests_relevant_columns_without_letters")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn ignores_cols_in_from_clause(pool: PgPool) {
        let setup = r#"
        create schema private;

        create table private.users (
            id serial primary key,
            name text,
            address text,
            email text,
            public boolean
        );
    "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement("select * from <sql>")
                    .type_sql("private<1>.users")
                    .comment("No column suggestions."),
            )
            .snapshot("ignores_cols_in_from_clause")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn prefers_columns_of_mentioned_tables(pool: PgPool) {
        let setup = r#"
        create schema private;

        create table private.users (
            id1 serial primary key,
            name1 text,
            address1 text,
            email1 text,
            user_settings jsonb
        );

        create table public.users (
            id2 serial primary key,
            name2 text,
            address2 text,
            email2 text,
            settings jsonb
        );
    "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement("<sql> from public.users")
                    .type_sql("select address2<1>")
                    .comment("Should suggest address 2 from public table"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement("<sql> from private.users")
                    .type_sql("select address1<1>")
                    .comment("Should suggest address 1 from private table"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement("<sql> from private.users")
                    .type_sql("select settings<1>")
                    .comment("Should prioritize columns starting with s"),
            )
            .snapshot("prefers_columns_of_mentioned_tables")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn filters_out_by_aliases_in_join_on(pool: PgPool) {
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
                    .inside_static_statement(
                        "select u.id, p.content from auth.users u join auth.posts p <sql>",
                    )
                    .type_sql("on u<1>.id = p.<2>user_id")
                    .comment("Should prefer primary indices here.")
                    .comment("We should only get columns from the auth.posts table."),
            )
            .snapshot("filters_out_by_aliases_in_join_on")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn filters_out_by_aliases_in_select(pool: PgPool) {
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
                    .inside_static_statement(
                        "<sql> from auth.users u join auth.posts p on u.id = p.user_id;",
                    )
                    .type_sql("select u.id, p.pid<1>")
                    .comment("We should only get columns from the auth.posts table."),
            )
            .snapshot("filters_out_by_aliases_in_select")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn does_not_complete_cols_in_join_clauses(pool: PgPool) {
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

        TestCompletionsSuite::new(&pool, Some(setup)).with_case(
        TestCompletionsCase::new()
            .type_sql("select u.uid, p.content from auth<1>.users<2> u join auth.posts p on u.uid = p.user_id")
            .comment("Schema suggestions should be prioritized, since we want to push users to specify them.")
            .comment("Here, we shouldn't have schema completions.")
        ).snapshot("does_not_complete_cols_in_join_clauses").await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_in_join_on_clause(pool: PgPool) {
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

        TestCompletionsSuite::new(&pool, Some(setup)).with_case(
            TestCompletionsCase::new()
                .inside_static_statement(
                    "select u.id, auth.posts.content from auth.users u join auth.posts p on <sql>",
                )
                .type_sql("<1>p.user_id<2> = u.uid<3>;")
                .comment("Should prioritize primary keys here.")
                .comment("Should only consider columns from auth.posts here.")
                .comment("Should only consider columns from auth.users here.")
        ).snapshot("completes_in_join_on_clause").await;
    }

    #[pgls_test_utils::db_test]
    async fn prefers_not_mentioned_columns(pool: PgPool) {
        let setup = r#"
            create schema auth;

            create table public.one (
                id serial primary key,
                a text,
                b text,
                z text
            );

            create table public.two (
                id serial primary key,
                c text,
                d text,
                e text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        "<sql> from public.one o join public.two on o.id = t.id;",
                    )
                    .type_sql("select o.id, a, <1>b, c, d, e, <2>z")
                    .comment("Should have low priority for `a`, since it's already mentioned.")
                    .comment("Should have high priority of id of table two, but not one, since it's already mentioned.")
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        "<sql> from public.one o join public.two on o.id = t.id;",
                    )
                    .type_sql("select id, a, b, c, d, e, <1>z")
                    .comment("`id` could be from both tables, so both priorities are lowered."),
            )
            .snapshot("prefers_not_mentioned_columns")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_columns_in_insert_clause(pool: PgPool) {
        let setup = r#"
            create table instruments (
                id bigint primary key generated always as identity,
                name text not null,
                z text
            );

            create table others (
                id serial primary key,
                a text,
                b text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("insert into instruments (id, name) values (1, 'my_bass');"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql(r#"insert into instruments ("id", "name") values (1, 'my_bass');"#),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"insert into instruments (<sql>, name) values ('my_bass');"#,
                    )
                    .type_sql("id, <1>z")
                    .comment("`name` is already written, so z should be suggested."),
            )
            .snapshot("suggests_columns_in_insert_clause")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_columns_in_where_clause(pool: PgPool) {
        let setup = r#"
            create table instruments (
                id bigint primary key generated always as identity,
                name text not null,
                z text, 
                created_at timestamp with time zone default now()
            );

            create table others (
                a text,
                b text,
                c text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        "select name from instruments i join others o on i.z = o.a <sql>",
                    )
                    .type_sql("where o.<1>a = <2>i.z and <3>i.id > 5;")
                    .comment("should respect alias specification")
                    .comment("should not prioritize suggest columns or schemas (right side of binary expression)")
                    .comment("should prioritize columns that aren't already mentioned"),
            )
            .snapshot("suggests_columns_in_where_clause")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_columns_in_alter_table_and_drop_table(pool: PgPool) {
        let setup = r#"
            create table instruments (
                id bigint primary key generated always as identity,
                name text not null,
                z text, 
                created_at timestamp with time zone default now()
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new().type_sql("alter table instruments drop column name"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table instruments drop column if exists name"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table instruments alter column name set default"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table instruments alter name set default"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table public.instruments alter column name"),
            )
            .with_case(TestCompletionsCase::new().type_sql("alter table instruments alter name"))
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table instruments rename name to new_col"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .type_sql("alter table public.instruments rename column name to new_col"),
            )
            .snapshot("suggests_columns_in_alter_table_and_drop_table")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn suggests_columns_policy_using_clause(pool: PgPool) {
        let setup = r#"
            create table instruments (
                id bigint primary key generated always as identity,
                name text not null,
                z text, 
                created_at timestamp with time zone default now()
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"create policy "my_pol" on public.instruments for select using (<sql>)"#,
                    )
                    .type_sql("id = 1 and created_at > '2025-01-01'"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"create policy "my_pol" on public.instruments for insert with check (<sql>)"#,
                    )
                    .type_sql("id = 1 and created_at > '2025-01-01'"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"create policy "my_pol" on public.instruments for update using (true) with check (<sql>)"#,
                    )
                    .type_sql("id = 1"),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"alter policy "my_pol" on public.instruments to public using (<sql>)"#,
                    )
                    .type_sql("id = 1"),
            )
            .snapshot("suggests_columns_policy_using_clause")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_quoted_columns(pool: PgPool) {
        let setup = r#"
            create schema if not exists private;
            
            create table private.users (
                id serial primary key,
                email text unique not null,
                name text not null,
                "quoted_column" text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new().type_sql(r#"select "email" from "private"."users";"#),
            )
            .snapshot("completes_quoted_columns")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_quoted_columns_with_aliases(pool: PgPool) {
        let setup = r#"
            create schema if not exists private;
            
            create table private.users (
                id serial primary key,
                email text unique not null,
                name text not null,
                "quoted_column" text
            );

            create table public.names (
                uid serial references private.users(id),
                name text
            );
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(
                TestCompletionsCase::new()
                    .type_sql(r#"select "pr"."email" from private.users "pr""#),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(r#"<sql> from private.users "pr""#)
                    .type_sql(r#"select "email""#),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(r#"<sql> from private.users "pr""#)
                    .type_sql(r#"select pr."email""#),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(r#"<sql> from private.users "pr""#)
                    .type_sql(r#"select "pr"."email""#),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(r#"<sql> from private.users "pr""#)
                    .type_sql(r#"select pr.<1>email"#)
                    .comment("not quoted here, since the alias isn't."),
            )
            .with_case(
                TestCompletionsCase::new()
                    .inside_static_statement(
                        r#"<sql> from private.users "pr" join public.names n on pr.id = n.uid;"#,
                    )
                    .type_sql(r#"select "pr"."email", n.uid"#),
            )
            .snapshot("completes_quoted_columns_with_aliases")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_the_table_an_identifier_names(pool: PgPool) {
        let setup = r#"
            create table "MyTable" (quoted_id int);
            create table mytable (folded_id int);
            create table "a""b" (escaped_id int);
        "#;
        pool.execute(setup).await.unwrap();

        // Unquoted names are downcased, quoted names keep their case and unescape `""`.
        for (table, column) in [
            (r#""MyTable""#, "quoted_id"),
            ("MyTable", "folded_id"),
            (r#""a""b""#, "escaped_id"),
        ] {
            let others = ["quoted_id", "folded_id", "escaped_id"]
                .into_iter()
                .filter(|other| *other != column)
                .map(|other| CompletionAssertion::LabelNotExists(other.into()));
            assert_complete_results(
                format!(
                    "select t.{} from {table} t",
                    QueryWithCursorPosition::cursor_marker()
                )
                .as_str(),
                std::iter::once(CompletionAssertion::Label(column.into()))
                    .chain(others)
                    .collect(),
                None,
                &pool,
            )
            .await;
        }
    }

    /// The labels of the columns offered at the cursor, best first, on a Postgres 18 server.
    async fn columns_at(query: &str, pool: &PgPool) -> Vec<String> {
        columns_on(180000, query, pool).await
    }

    /// The labels of the columns offered at the cursor, best first, as if the server had the
    /// version `version_num`. The test database can be older than the syntax under test.
    async fn columns_on(version_num: i64, query: &str, pool: &PgPool) -> Vec<String> {
        let (tree, mut snapshot) = get_test_deps(None, query.into(), pool).await;
        snapshot.version.version_num = Some(version_num);
        let params = get_test_params(&tree, &snapshot, query.into());
        complete(params)
            .into_iter()
            .filter(|item| item.kind == CompletionItemKind::Column)
            .map(|item| item.label)
            .collect()
    }

    #[pgls_test_utils::db_test]
    async fn completes_columns_after_opening_parenthesis(pool: PgPool) {
        pool.execute("create table public.users (id serial primary key, name text);")
            .await
            .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            "select ({}) from users",
            "select * from users where ({})",
            "insert into users ({})",
            // Without the closing parenthesis.
            "insert into users ({}",
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            let mut columns = columns_at(&query, &pool).await;
            columns.truncate(2);
            columns.sort();
            assert_eq!(columns, ["id", "name"], "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_update_and_delete_aliases(pool: PgPool) {
        pool.execute(
            r#"
            create table public.users (id serial primary key, name text);
            create table public.posts (post_id int, title text);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for (sql, expected) in [
            ("update users u set name = 'x' where u.{}", ["id", "name"]),
            (
                "update users as u set name = 'x' returning u.{}",
                ["id", "name"],
            ),
            ("delete from users u where u.{}", ["id", "name"]),
            ("delete from users as u returning u.{}", ["id", "name"]),
            (
                "delete from users u using posts p where p.{}",
                ["post_id", "title"],
            ),
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            let mut columns = columns_at(&query, &pool).await;
            columns.sort();
            assert_eq!(columns, expected, "{sql}");
        }
    }

    /// The source after applying the completion of the column `label` at the cursor.
    async fn apply_column(query: &str, label: &str, pool: &PgPool) -> String {
        let (tree, snapshot) = get_test_deps(None, query.into(), pool).await;
        let params = get_test_params(&tree, &snapshot, query.into());
        let (_, mut source) = QueryWithCursorPosition::from(query).get_text_and_position();
        let item = complete(params)
            .into_iter()
            .find(|item| item.kind == CompletionItemKind::Column && item.label == label)
            .unwrap_or_else(|| panic!("no column {label} in {query}"));
        let edit = item.completion_text.unwrap();
        source.replace_range(std::ops::Range::<usize>::from(edit.range), &edit.text);
        source
    }

    #[pgls_test_utils::db_test]
    async fn qualifies_columns_with_the_alias_of_their_schema(pool: PgPool) {
        pool.execute(
            r#"
            create schema auth;
            create table public.users (name text);
            create table auth.users (auth_only int);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        // Both aliases stand for a table named `users`; the aliases are kept in a hash map, so
        // a lookup by the table name alone picks either.
        let query = format!(
            "update public.users u set name = 1 from auth.users p where auth_{cursor}only = 1"
        );
        for _ in 0..20 {
            assert_eq!(
                apply_column(&query, "auth_only", &pool).await,
                "update public.users u set name = 1 from auth.users p where p.auth_only = 1"
            );
        }
    }

    #[pgls_test_utils::db_test]
    async fn keeps_escaped_quotes_of_aliases(pool: PgPool) {
        pool.execute("create table public.users (id int, name text);")
            .await
            .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        assert_eq!(
            apply_column(
                &format!(r#"update users as "a""b" set name = 1 where "i{cursor}d" = 1"#),
                "id",
                &pool
            )
            .await,
            r#"update users as "a""b" set name = 1 where "a""b"."id" = 1"#
        );
        assert_eq!(
            apply_column(
                &format!(r#"select "{cursor} from users as "a""b""#),
                "id",
                &pool
            )
            .await,
            r#"select "a""b"."id" from users as "a""b""#
        );
    }

    #[pgls_test_utils::db_test]
    async fn completes_columns_of_old_and_new_in_returning(pool: PgPool) {
        pool.execute(
            r#"
            create table public.users (id serial primary key, name text);
            create table public.posts (post_id int, title text);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            "update users set name = 'x' returning old.{}",
            "update users set name = 'x' returning new.{}",
            "insert into users (name) values ('x') returning new.{}",
            "delete from users returning old.{}",
            "merge into users u using posts p on u.id = p.post_id when matched then delete returning old.{}",
            "with d as (delete from users returning old.{}) select * from d",
            // `WITH (...)` renames them.
            "update users set name = 'x' returning with (old as o, new as \"N\") \"N\".id, o.{}",
            // A FROM item named `new` doesn't hide a name given in `WITH (...)`.
            "update users set name = 'x' from posts as new returning with (new as new) new.{}",
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            assert_eq!(columns_at(&query, &pool).await, ["id", "name"], "{sql}");
        }

        assert_eq!(
            columns_at(
                &format!("delete from users returning old.na{cursor}"),
                &pool
            )
            .await,
            ["name"]
        );
        // A FROM item named `old` hides the default name.
        assert_eq!(
            columns_at(
                &format!("update users set name = 'x' from posts as old returning old.{cursor}"),
                &pool
            )
            .await,
            ["post_id", "title"]
        );
        // `old` is renamed, and outside RETURNING there is no `old`.
        for sql in [
            "update users set name = 'x' returning with (old as o) old.{}",
            "update users set name = 'x' where old.{} returning old.id",
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            assert_eq!(columns_at(&query, &pool).await, [""; 0], "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn no_old_and_new_before_postgres_18(pool: PgPool) {
        pool.execute("create table public.users (id serial primary key, name text);")
            .await
            .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            "update users set name = 'x' returning old.{}",
            "update users set name = 'x' returning with (old as o) o.{}",
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            assert_eq!(columns_on(170000, &query, &pool).await, [""; 0], "{sql}");
        }
        // The target's columns are still offered.
        let mut columns = columns_on(
            170000,
            &format!("update users set name = 'x' returning {cursor}"),
            &pool,
        )
        .await;
        columns.truncate(2);
        columns.sort();
        assert_eq!(columns, ["id", "name"]);
    }

    #[pgls_test_utils::db_test]
    async fn completes_columns_in_returning(pool: PgPool) {
        pool.execute(
            r#"
            create table public.users (id serial primary key, name text);
            create table public.posts (post_id int, title text);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        // The columns of the target come first.
        let mut columns = columns_at(
            &format!("update users set name = 'x' returning {cursor}"),
            &pool,
        )
        .await;
        columns.truncate(2);
        columns.sort();
        assert_eq!(columns, ["id", "name"]);

        // No columns while `WITH (...)` is typed.
        for sql in [
            "update users set name = 'x' returning with ({})",
            "update users set name = 'x' returning with (old {})",
            "update users set name = 'x' returning with (old as {})",
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            assert_eq!(columns_at(&query, &pool).await, [""; 0], "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_in_merge(pool: PgPool) {
        let setup = r#"
            create table public.users (id serial primary key, name text);
            create table public.posts (post_id int, title text);
        "#;

        TestCompletionsSuite::new(&pool, Some(setup))
            .with_case(TestCompletionsCase::new().type_sql(
                "merge into users u using posts p on p.post_id = u.id \
                 when matched and p.title <> u.name then update set name = p.title \
                 when not matched then insert (id, name) values (p.post_id, p.title);",
            ))
            .snapshot("completes_in_merge")
            .await;
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_a_privilege(pool: PgPool) {
        pool.execute(
            "create table public.users (id int, name text); create table public.posts (title text);",
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();
        let users = &["id", "name"][..];

        for (sql, expected) in [
            ("grant select ({}) on users to bob", users),
            ("grant select (id), update ({}) on users to bob", users),
            ("revoke select ({}) on public.users from bob", users),
            // Not without parentheses.
            ("grant select {} on users to bob", &[]),
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            assert_eq!(columns_at(&query, &pool).await, expected, "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_merge_aliases(pool: PgPool) {
        pool.execute(
            r#"
            create table public.users (id serial primary key, name text);
            create table public.posts (post_id int, title text);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();
        let merge = "merge into users u using posts as p on p.post_id = u.id";

        for (sql, columns) in [
            (
                "merge into users u using posts p on p.{}",
                &["post_id", "title"][..],
            ),
            (
                "merge into users u using posts p on p.post_id = u.{}",
                &["id", "name"],
            ),
            ("{merge} when matched and u.{} then delete", &["id", "name"]),
            (
                "{merge} when matched then update set name = p.{}",
                &["post_id", "title"],
            ),
            (
                "{merge} when not matched then insert (id) values (p.{})",
                &["post_id", "title"],
            ),
            (
                "{merge} when matched then delete returning p.{}",
                &["post_id", "title"],
            ),
        ] {
            let query = sql
                .replace("{merge}", merge)
                .replace("{}", &cursor.to_string());
            assert_eq!(columns_at(&query, &pool).await, columns, "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_no_target_columns_in_insert_values(pool: PgPool) {
        pool.execute("create table public.users (id int, usr_label text);")
            .await
            .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for (sql, offered) in [
            ("insert into users (id, usr_label) values ({})", false),
            (
                "insert into users as u (id, usr_label) values (1, {})",
                false,
            ),
            ("insert into public.users values (1, 'a'), (2, us{})", false),
            ("insert into users values (users.{})", false),
            // A subquery sees the tables of its FROM.
            (
                "insert into users (id) values ((select {} from users))",
                true,
            ),
            ("insert into users (id, {}) values (1, 'a')", true),
            ("insert into users (id) values (1) returning {}", true),
            ("insert into users (id) select {} from users", true),
        ] {
            let query = sql.replace("{}", &cursor.to_string());
            let columns = columns_at(&query, &pool).await;
            assert_eq!(
                columns.contains(&"usr_label".to_string()),
                offered,
                "{sql}: {columns:?}"
            );
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_columns_each_merge_branch_sees(pool: PgPool) {
        pool.execute(
            r#"
            create table public.tgt (tgt_id int, tgt_label text);
            create table public.src (src_id int, src_label text);
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();
        let merge = "merge into tgt t using src s on s.src_id = t.tgt_id";
        let target = &["tgt_id", "tgt_label"][..];
        let source = &["src_id", "src_label"][..];
        let both = &["src_id", "src_label", "tgt_id", "tgt_label"][..];
        let none = &[][..];

        for (sql, expected) in [
            ("{merge} when matched and {} then delete", both),
            ("{merge} when matched then update set tgt_label = {}", both),
            // `NOT MATCHED [BY TARGET]` only sees the source.
            ("{merge} when not matched then insert values ({})", source),
            (
                "{merge} when not matched by target and {} then do nothing",
                source,
            ),
            ("{merge} when not matched then insert values (t.{})", none),
            // `NOT MATCHED BY SOURCE` only sees the target.
            (
                "{merge} when not matched by source and {} then delete",
                target,
            ),
            (
                "{merge} when not matched by source then update set tgt_label = s.{}",
                none,
            ),
            // The target columns of INSERT and UPDATE.
            ("{merge} when not matched then insert ({})", target),
            ("{merge} when matched then update set {}", target),
            // The same table as target and source stays visible. Columns of tables the
            // statement doesn't mention are offered anyway, ranked lower.
            (
                "merge into tgt a using tgt b on a.tgt_id = b.tgt_id when not matched then insert values ({})",
                both,
            ),
        ] {
            let query = sql
                .replace("{merge}", merge)
                .replace("{}", &cursor.to_string());
            let mut columns = columns_at(&query, &pool).await;
            columns.retain(|column| column.starts_with("tgt_") || column.starts_with("src_"));
            columns.sort();
            assert_eq!(columns, expected, "{sql}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_a_column_named_period_in_a_key(pool: PgPool) {
        pool.execute("create table public.t (period int);")
            .await
            .unwrap();

        // `period` is an unreserved keyword that may come before the column of a temporal key,
        // and here it is the column itself.
        let cursor = QueryWithCursorPosition::cursor_marker();
        for (before, after) in [("per", "iod"), ("period", ""), ("", "period")] {
            for query in [
                format!("create table t (period int, primary key ({before}{cursor}{after}));"),
                format!(
                    "create table u (period int, foreign key (period) references t ({before}{cursor}{after}));"
                ),
            ] {
                let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
                let items = complete(get_test_params(&tree, &snapshot, query.as_str().into()));

                let item = items
                    .iter()
                    .find(|item| item.label == "period")
                    .unwrap_or_else(|| panic!("no completion for `period` in {query}"));
                assert_eq!(item.kind, CompletionItemKind::Column, "{query}");
                assert_eq!(item.description, "public.t", "{query}");
                assert_eq!(item.detail.as_deref(), Some("int4"), "{query}");
            }
        }
    }

    /// Columns with the same name in different tables are different items.
    #[pgls_test_utils::db_test]
    async fn completes_same_named_columns_of_each_table(pool: PgPool) {
        pool.execute(
            "create table public.users (id int, created_at timestamptz, name text);
             create table public.posts (id int, created_at timestamptz, title text);",
        )
        .await
        .unwrap();

        let cursor = QueryWithCursorPosition::cursor_marker();
        let aliased = format!("select {cursor} from users u join posts p on true");
        let unaliased = format!("select {cursor} from users join posts on true");
        for (query, label, expected) in [
            (
                &aliased,
                "id",
                [("public.posts", "p.id"), ("public.users", "u.id")],
            ),
            (
                &aliased,
                "created_at",
                [
                    ("public.posts", "p.created_at"),
                    ("public.users", "u.created_at"),
                ],
            ),
            (
                &unaliased,
                "id",
                [("public.posts", "id"), ("public.users", "id")],
            ),
        ] {
            let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
            let items = complete(get_test_params(&tree, &snapshot, query.as_str().into()));

            let mut found: Vec<(&str, &str)> = items
                .iter()
                .filter(|item| item.label == label && item.kind == CompletionItemKind::Column)
                .filter_map(|item| {
                    let text = item.completion_text.as_ref()?;
                    Some((item.description.as_str(), text.text.as_str()))
                })
                .collect();
            found.sort();
            assert_eq!(found, expected, "{query} → {label}");
        }
    }

    /// The cursor is a byte offset, also after multibyte characters earlier in the statement.
    #[pgls_test_utils::db_test]
    async fn completes_columns_after_multibyte_characters(pool: PgPool) {
        pool.execute("create table public.users (id int, name text, note text);")
            .await
            .unwrap();

        let cursor = QueryWithCursorPosition::cursor_marker();
        for literal in ["'ä'", "'🦀'", "'ああ'"] {
            let query =
                format!("select * from users where note = {literal} and na{cursor} or true");
            let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
            let items = complete(get_test_params(&tree, &snapshot, query.as_str().into()));

            let first = items
                .first()
                .unwrap_or_else(|| panic!("no completions in {query}"));
            assert_eq!(first.label, "name", "{query}");
            assert_eq!(first.kind, CompletionItemKind::Column, "{query}");
        }
    }

    /// The columns of CTEs and subqueries in FROM, with their inferred types, by the name of the
    /// CTE or the alias of the subquery. Unqualified, they rank with the columns of the tables
    /// of the statement.
    #[pgls_test_utils::db_test]
    async fn completes_the_columns_of_ctes_and_subqueries(pool: PgPool) {
        pool.execute("create table public.users (id int primary key, name text);")
            .await
            .unwrap();

        let cursor = QueryWithCursorPosition::cursor_marker();
        for (query, expected) in [
            (
                format!(
                    "with c as (select id, name as user_name from users) select c.{cursor} from c"
                ),
                vec![("id", "c", "int4"), ("user_name", "c", "text")],
            ),
            (
                format!("with c as (select id from users) select x.{cursor} from c x"),
                vec![("id", "c", "int4")],
            ),
            (
                format!(
                    "with a as (select id from users), b(twice) as (select id * 2 from a) select b.{cursor} from b"
                ),
                vec![("twice", "b", "int4")],
            ),
            (
                format!("select s.{cursor} from (select id, name from users) as s(user_id)"),
                vec![("name", "s", "text"), ("user_id", "s", "int4")],
            ),
            (
                format!(
                    "with c as (select 'x' as label) select s.{cursor} from (select label from c) s"
                ),
                vec![("label", "s", "text")],
            ),
            (
                format!(
                    "with c as (select id as user_id from users) select * from c where {cursor}"
                ),
                vec![
                    ("id", "public.users", "int4"),
                    ("name", "public.users", "text"),
                    ("user_id", "c", "int4"),
                ],
            ),
        ] {
            let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
            let catalog = pgls_catalog::Catalog::from_snapshot(snapshot.clone());
            let items = complete(crate::CompletionParams {
                catalog: Some(&catalog),
                search_path: &["public".to_owned()],
                session_search_path: &["public".to_owned()],
                ..get_test_params(&tree, &snapshot, query.as_str().into())
            });

            let mut found: Vec<(&str, &str, &str)> = items
                .iter()
                .take(expected.len())
                .map(|item| {
                    (
                        item.label.as_str(),
                        item.description.as_str(),
                        item.detail.as_deref().unwrap_or_default(),
                    )
                })
                .collect();
            found.sort();
            assert_eq!(found, expected, "{query}");
        }
    }

    /// In the body of a SQL function, the queries of CTEs see the function's parameters.
    #[pgls_test_utils::db_test]
    async fn completes_cte_columns_over_function_parameters(pool: PgPool) {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let query = format!(
            "with c as (select user_id * 2 as twice, names[1] as first_name) select c.{cursor} from c"
        );
        let (tree, snapshot) = get_test_deps(None, query.as_str().into(), &pool).await;
        let catalog = pgls_catalog::Catalog::from_snapshot(snapshot.clone());
        let param = |name: &str, type_name: &str, is_array| pgls_resolve::FunctionParam {
            name: Some(name.to_owned()),
            type_schema: Some("pg_catalog".to_owned()),
            type_name: type_name.to_owned(),
            is_array,
            mode: pgls_query::protobuf::FunctionParameterMode::FuncParamIn,
        };
        let function = pgls_resolve::FunctionContext {
            function_name: "fn".to_owned(),
            params: vec![
                param("user_id", "int4", false),
                param("names", "text", true),
            ],
            plpgsql: None,
            volatility: None,
        };
        let items = complete(crate::CompletionParams {
            catalog: Some(&catalog),
            search_path: &["public".to_owned()],
            session_search_path: &["public".to_owned()],
            function: Some(&function),
            ..get_test_params(&tree, &snapshot, query.as_str().into())
        });

        let mut found: Vec<(&str, &str)> = items
            .iter()
            .filter(|item| item.kind == CompletionItemKind::Column)
            .map(|item| {
                (
                    item.label.as_str(),
                    item.detail.as_deref().unwrap_or_default(),
                )
            })
            .collect();
        found.sort();
        assert_eq!(found, [("first_name", "text"), ("twice", "int4")]);
    }

    /// The columns offered for `query`, in their order, with the schema they are of, when the
    /// search path at the statement is `search_path`.
    fn offered_columns(
        snapshot: &pgls_catalog::Snapshot,
        query: &str,
        search_path: &[&str],
    ) -> Vec<(String, String)> {
        let query = query.replace('|', &QueryWithCursorPosition::cursor_marker().to_string());
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("the SQL grammar");
        let sql = QueryWithCursorPosition::from(query.as_str());
        let tree = parser.parse(sql.to_string(), None).expect("a tree");
        let catalog = pgls_catalog::Catalog::from_snapshot(snapshot.clone());
        let search_path: Vec<String> = search_path.iter().map(|s| (*s).to_owned()).collect();
        complete(crate::CompletionParams {
            catalog: Some(&catalog),
            search_path: &search_path,
            session_search_path: &search_path,
            ..get_test_params(&tree, snapshot, sql)
        })
        .into_iter()
        .filter(|item| item.kind == CompletionItemKind::Column)
        .map(|item| (item.label, item.description))
        .collect()
    }

    /// The first items are exactly the columns of `table`.
    fn assert_first(items: &[(String, String)], table: &str, columns: &[&str], query: &str) {
        let first: Vec<_> = items
            .iter()
            .take(columns.len())
            .map(|(label, description)| (label.as_str(), description.as_str()))
            .collect();
        let expected: Vec<_> = columns.iter().map(|column| (*column, table)).collect();
        assert_eq!(first, expected, "{query}");
    }

    /// Every tenant's schema has the same tables, more of them than there are items.
    #[pgls_test_utils::db_test]
    async fn offers_the_columns_of_the_table_that_the_search_path_finds(pool: PgPool) {
        let setup: String = (0..60)
            .map(|n| {
                format!(
                    "create schema tenant_{n};
                    create table tenant_{n}.orders (id int, amount int, note text);
                    create table tenant_{n}.items (id int, order_id int, price int);"
                )
            })
            .collect();
        pool.execute(sqlx::AssertSqlSafe(setup)).await.unwrap();
        let snapshot = pgls_catalog::Snapshot::load(&pool).await.unwrap();
        let orders = ["amount", "id", "note"];
        let columns = |query: &str, path: &[&str]| offered_columns(&snapshot, query, path);

        for query in [
            "select | from orders",
            "select * from orders where |",
            "select * from orders o where o.|",
            "insert into orders (|",
        ] {
            let items = columns(query, &["tenant_7", "public"]);
            assert_first(&items, "tenant_7.orders", &orders, query);

            // The search path finds none: each name comes once before one repeats.
            let items = columns(query, &["public"]);
            let labels: Vec<_> = items.iter().take(3).map(|(label, _)| label).collect();
            assert_eq!(labels, orders, "{query}");
        }

        let query = "select | from tenant_3.orders";
        assert_first(
            &columns(query, &["tenant_7"]),
            "tenant_3.orders",
            &orders,
            query,
        );

        // The table with a schema and the one without.
        let query = "select | from tenant_3.orders join items on true";
        let items = columns(query, &["tenant_7"]);
        assert_first(&items, "tenant_3.orders", &orders, query);
        let mut rest = items[3..6].to_vec();
        rest.sort();
        let of_items = |label: &str| (label.to_owned(), "tenant_7.items".to_owned());
        assert_eq!(rest, ["id", "order_id", "price"].map(of_items));

        // Both without a schema.
        let query = "select | from orders o join items i on true";
        let items = columns(query, &["tenant_7"]);
        assert!(
            items[..6]
                .iter()
                .all(|(_, table)| table.starts_with("tenant_7.")),
            "{items:?}"
        );

        // A CTE that shadows the tables.
        let query = "with orders as (select 1 as total) select | from orders";
        let items = columns(query, &["tenant_7"]);
        let position = |item: (&str, &str)| {
            items
                .iter()
                .position(|(label, table)| (label.as_str(), table.as_str()) == item)
        };
        assert!(
            position(("total", "orders")).is_some_and(|at| at < 4),
            "{items:?}"
        );
    }

    #[pgls_test_utils::db_test]
    async fn prefers_the_users_of_the_search_path_to_auth_users(pool: PgPool) {
        let setup = "
            create schema auth;
            create table auth.users (id uuid, aud text, email text);
            create table public.users (id uuid, name text);
        ";
        pool.execute(setup).await.unwrap();
        let snapshot = pgls_catalog::Snapshot::load(&pool).await.unwrap();
        for (path, first, columns) in [
            (["public", "auth"], "public.users", &["id", "name"][..]),
            (
                ["auth", "public"],
                "auth.users",
                &["aud", "email", "id"][..],
            ),
        ] {
            let query = "select | from users";
            let items = offered_columns(&snapshot, query, &path);
            assert_first(&items, first, columns, query);
        }
        // What only the other table has is still found.
        let items = offered_columns(&snapshot, "select em| from users", &["public"]);
        assert!(
            items.contains(&("email".into(), "auth.users".into())),
            "{items:?}"
        );
    }
}
