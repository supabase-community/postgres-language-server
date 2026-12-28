#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::cell::RefCell;
use std::collections::HashMap;

use pgls_catalog::{Catalog, Schema, Snapshot, Table};
use pgls_hover::{OnHoverParams, RelationSizes, on_hover};
use pgls_resolve::{ResolveParams, resolve};
use pgls_test_utils::QueryWithCursorPosition;
use pgls_text_size::TextSize;
use sqlx::{Executor, PgPool};

/// The sizes that a hover asked for, none of which it gets.
#[derive(Default)]
struct AskedSizes {
    tables: RefCell<Vec<Table>>,
    schemas: RefCell<Vec<Schema>>,
}

impl RelationSizes for AskedSizes {
    fn table_bytes(&self, table: &Table) -> Option<i64> {
        self.tables.borrow_mut().push(table.clone());
        None
    }

    fn schema_size(&self, schema: &Schema) -> Option<String> {
        self.schemas.borrow_mut().push(schema.clone());
        None
    }
}

/// The sizes that the database has, of the objects of [`AskedSizes`], as the workspace looks
/// them up.
#[derive(Default)]
struct KnownSizes {
    tables: HashMap<i64, i64>,
    schemas: HashMap<i64, String>,
}

impl KnownSizes {
    async fn of(asked: AskedSizes, test_db: &PgPool) -> Self {
        let mut known = Self::default();
        let mut conn = test_db.acquire().await.unwrap();
        for table in asked.tables.into_inner() {
            if let Some(bytes) = pgls_catalog::sizes::table_bytes(&mut conn, &table)
                .await
                .unwrap()
            {
                known.tables.insert(table.id, bytes);
            }
        }
        for schema in asked.schemas.into_inner() {
            if let Some(size) = pgls_catalog::sizes::schema_size(&mut conn, &schema)
                .await
                .unwrap()
            {
                known.schemas.insert(schema.id, size);
            }
        }
        known
    }
}

impl RelationSizes for KnownSizes {
    fn table_bytes(&self, table: &Table) -> Option<i64> {
        self.tables.get(&table.id).copied()
    }

    fn schema_size(&self, schema: &Schema) -> Option<String> {
        self.schemas.get(&schema.id).cloned()
    }
}

async fn test_hover_at_cursor(name: &str, query: String, setup: Option<&str>, test_db: &PgPool) {
    test_hover_at_cursor_on(name, query, setup, test_db, None).await;
}

/// Like [`test_hover_at_cursor`], as if the server had the version `version_num`, like `180000`.
async fn test_hover_at_cursor_on(
    name: &str,
    query: String,
    setup: Option<&str>,
    test_db: &PgPool,
    version_num: Option<i64>,
) {
    test_hover_in_file(name, "", query, setup, test_db, version_num).await;
}

/// Like [`test_hover_at_cursor_on`], with the statements of `file` before `query` in the same
/// file. Like the workspace, hover sees the database with their changes applied.
async fn test_hover_in_file(
    name: &str,
    file: &str,
    query: String,
    setup: Option<&str>,
    test_db: &PgPool,
    version_num: Option<i64>,
) {
    if let Some(setup) = setup {
        test_db
            .execute(sqlx::AssertSqlSafe(setup))
            .await
            .expect("Failed to setup test database");
    }

    let mut snapshot = Snapshot::load(test_db)
        .await
        .expect("Failed to load snapshot");
    if version_num.is_some() {
        snapshot.version.version_num = version_num;
    }
    let search_path = snapshot.expand_search_path(&["public".to_owned()]);
    let mut catalog = Catalog::from_snapshot(snapshot);
    for stmt in pgls_query::parse(file).unwrap().stmts() {
        catalog.apply(stmt, &search_path, None);
    }
    let snapshot = catalog.snapshot().unwrap();

    let (position, sql) = QueryWithCursorPosition::from(query).get_text_and_position();

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
        .expect("Error loading sql language");

    let tree = parser.parse(&sql, None).unwrap();
    let ast = pgls_query::parse(&sql)
        .ok()
        .map(|parsed| parsed.into_root().unwrap());

    // What the workspace passes: the references at the cursor.
    let position = TextSize::new(position as u32);
    let references = ast
        .as_ref()
        .map(|stmt| {
            resolve(ResolveParams {
                stmt,
                catalog: &catalog,
                search_path: &search_path,
                function: None,
                transition_tables: None,
                sql: Some(&sql),
                collect_references: true,
                collect_lookups: false,
            })
            .references
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|reference| {
            reference
                .span()
                .is_some_and(|span| span.contains_inclusive(position))
        })
        .collect::<Vec<_>>();

    // Hover asks for the sizes of what it shows; the second hover gets them from the database.
    let hover = |sizes: &dyn RelationSizes| {
        on_hover(OnHoverParams {
            position,
            snapshot: &snapshot,
            stmt_sql: &sql,
            ts_tree: &tree,
            references: &references,
            function: None,
            catalog: None,
            search_path: &[],
            sizes,
        })
        .unwrap_or_default()
    };
    let asked = AskedSizes::default();
    let without_sizes = hover(&asked);
    let sizes = KnownSizes::of(asked, test_db).await;
    let hover_results = hover(&sizes);
    if sizes.tables.is_empty() && sizes.schemas.is_empty() {
        assert_eq!(without_sizes, hover_results);
    }

    let mut snapshot = String::new();
    snapshot.push_str("# Input\n");
    snapshot.push_str("```sql\n");
    snapshot.push_str(file);
    snapshot.push_str(&sql);
    snapshot.push('\n');

    for _ in 0..usize::from(position) {
        snapshot.push(' ');
    }
    snapshot.push_str("↑ hovered here\n");

    snapshot.push_str("```\n\n");

    if hover_results.is_empty() {
        snapshot.push_str("# Hover Results\n");
        snapshot.push_str("No hover information found.\n");
    } else {
        snapshot.push_str("# Hover Results\n");
        for (i, result) in hover_results.iter().enumerate() {
            if i > 0 {
                snapshot.push_str("\n---\n\n");
            }
            snapshot.push_str(result);
            snapshot.push('\n');
        }
    }

    insta::with_settings!({
        prepend_module_to_snapshot => false,
    }, {
        insta::assert_snapshot!(name, snapshot);
    });
}

#[pgls_test_utils::db_test]
async fn test_function_hover_builtin_count(test_db: PgPool) {
    let query = format!(
        "select cou{}nt(*) from users",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("builtin_count", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_builtin_now(test_db: PgPool) {
    let query = format!(
        "select n{}ow() from users",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("builtin_now", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_builtin_sum(test_db: PgPool) {
    let query = format!(
        "select s{}um(id) from users",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("builtin_sum", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_custom_function(test_db: PgPool) {
    let setup = r#"
        create or replace function custom_add(a integer, b integer)
        returns integer
        language plpgsql
        immutable
        as $$
        begin
            return a + b;
        end;
        $$;
    "#;

    let query = format!(
        "select custom_a{}dd(1, 2)",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("custom_function", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_with_schema(test_db: PgPool) {
    let setup = r#"
        create schema test_schema;
        create or replace function test_schema.schema_func(text)
        returns text
        language sql
        stable
        as $$
            select $1 || ' processed';
        $$;
    "#;

    let query = format!(
        "select test_schema.schema_f{}unc('test')",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("function_with_schema", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_chosen_overload_created_in_file(test_db: PgPool) {
    let file = "create function pick(i integer) returns integer language sql as 'select i';
create function pick(t text) returns text language sql as 'select t';
";
    let query = format!(
        "select pi{}ck('42');",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_in_file(
        "chosen_overload_created_in_file",
        file,
        query,
        None,
        &test_db,
        None,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_defaults_and_variadic_created_in_file(test_db: PgPool) {
    let file = "create function greet(name text, greeting text default 'hi') returns setof text language sql as 'select name';
create function total(variadic xs integer[]) returns bigint language sql as 'select 1::bigint';
create function split(s text, out head text, out tail text) language sql as 'select s, s';
";
    for (name, query) in [
        ("defaults_created_in_file", "select gr{}eet('a');"),
        ("variadic_created_in_file", "select tot{}al(1, 2, 3);"),
        ("output_arguments_created_in_file", "select spl{}it('a');"),
    ] {
        let query = query.replace("{}", &QueryWithCursorPosition::cursor_marker().to_string());
        test_hover_in_file(name, file, query, None, &test_db, None).await;
    }
}

#[pgls_test_utils::db_test]
async fn test_procedure_hover_created_in_file(test_db: PgPool) {
    let file = "create procedure bump(amount integer, inout total integer) language sql as 'select total + amount';
";
    let query = format!(
        "call bu{}mp(1, 2);",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_in_file(
        "procedure_created_in_file",
        file,
        query,
        None,
        &test_db,
        None,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_with_table_ref(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        "select users.i{}d from users",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_hover", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_shows_generated_columns(test_db: PgPool) {
    let setup = r#"
        create table orders (
            price int not null,
            quantity int not null,
            total int generated always as (price * quantity) stored
        );
    "#;

    let query = format!(
        "select tot{}al from orders",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_hover_generated", query, Some(setup), &test_db).await;

    let query = format!(
        "select * from ord{}ers",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("table_hover_generated", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_in_join(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );

        create table posts (
            id serial primary key,
            user_id serial references users(id),
            content text
        );
    "#;

    let query = format!(
        "select * from users u join posts p on u.id = p.use{}r_id",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_hover_join", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_works(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        "select id from use{}rs",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("table_hover", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_select_star(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        "select * from use{}rs",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("table_hover_select_star", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_shows_nullable_and_basic_defaults(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            name text default 'anonymous',
            score int default 0,
            enabled bool default false,
            created_at timestamptz default now()
        );
    "#;

    let query = format!(
        "select * from use{}rs",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_hover_nullable_and_basic_defaults",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_no_hover_on_keyword(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        "sel{}ect id from users",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("no_hover_keyword", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn shortens_lengthy_functions(test_db: PgPool) {
    let setup = r#"
        create or replace function public.func(cool_stuff text,       something_else int,a_third_thing text)
        returns void
        language sql
        stable
        as $$
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
            select 1;
        $$;
    "#;

    let query = format!(
        "select public.fu{}nc()",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("lenghty_function", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_role_hover_create_role(test_db: PgPool) {
    let query = format!(
        "create role alternate_ow{}ner with superuser createdb login",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("role_create", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_role_hover_alter_role(test_db: PgPool) {
    let query = format!(
        "alter role test_log{}in set work_mem = '256MB'",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("role_alter", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_with_quoted_schema(test_db: PgPool) {
    let setup = r#"
        create schema auth;
        create table auth.users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        r#"select * from "auth".use{}rs"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("table_hover_quoted_schema", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_with_quoted_schema(test_db: PgPool) {
    let setup = r#"
        create schema auth;
        create or replace function auth.authenticate_user(user_email text)
        returns boolean
        language plpgsql
        security definer
        as $$
        begin
            return exists(select 1 from auth.users where email = user_email);
        end;
        $$;
    "#;

    let query = format!(
        r#"select "auth".authenticate_u{}ser('test@example.com')"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("function_hover_quoted_schema", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_with_quoted_schema_table(test_db: PgPool) {
    let setup = r#"
        create schema auth;
        create table auth.user_profiles (
            id serial primary key,
            user_id int not null,
            first_name varchar(100),
            last_name varchar(100)
        );
    "#;

    let query = format!(
        r#"select "auth"."user_profiles".first_n{}ame from "auth"."user_profiles""#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_hover_quoted_schema_table",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_with_quoted_table_name(test_db: PgPool) {
    let setup = r#"
        create schema auth;
        create table auth.users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        r#"select * from "auth"."use{}rs""#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_hover_quoted_table_name",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_with_quoted_column_name(test_db: PgPool) {
    let setup = r#"
        create schema auth;
        create table auth.users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        r#"select "ema{}il" from auth.users"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_hover_quoted_column_name",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_with_quoted_column_name_with_table(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            email varchar(255) not null
        );

        create table phone_nums (
            phone_id serial primary key,
            email varchar(255) not null,
            phone int
        );
    "#;

    let query = format!(
        r#"select phone, id from users join phone_nums on "users"."em{}ail" = phone_nums.email;"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_hover_quoted_column_name_with_table",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn hover_on_schemas(test_db: PgPool) {
    let setup = r#"
        create schema auth;

        create table auth.users (
            id serial primary key,
            email varchar(255) not null
        );
    "#;

    let query = format!(
        r#"select * from au{}th.users;"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("hover_on_schemas", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_policy_table_hover(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            name text
        );
    "#;

    test_db.execute(setup).await.unwrap();

    let query = format!(
        r#"create policy "my cool pol" on us{}ers for all to public with check (true);"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("create_policy", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_revoke_table_hover(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            name text
        );
    "#;

    test_db.execute(setup).await.unwrap();

    let query = format!(
        "revoke select on us{}ers from public;",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("revoke_select", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_grant_table_hover(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            name text
        );
    "#;

    test_db.execute(setup).await.unwrap();

    let query = format!(
        "grant select on us{}ers to public;",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("grant_select", query, None, &test_db).await;
}

#[pgls_test_utils::db_test]
async fn hover_on_composite_type(test_db: PgPool) {
    let setup = r#"create type compfoo as (f1 int, f2 text);"#;

    let query = format!(
        "create function getfoo() returns setof comp{}foo as $$ select fooid, fooname from foo $$ language sql;",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "hover_custom_type_with_properties",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn hover_on_enum_type(test_db: PgPool) {
    let setup = r#"create type compfoo as ENUM ('yes', 'no');"#;

    let query = format!(
        "create function getfoo() returns setof comp{}foo as $$ select fooid, fooname from foo $$ language sql;",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("hover_custom_type_enum", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn hover_type_in_select_clause(test_db: PgPool) {
    let setup = r#"create type compfoo as (f1 int, f2 text);"#;

    let query = format!(
        "select (co{}mpfoo).f1 from some_table s;",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("hover_type_in_select_clause", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn no_hover_results_over_params(test_db: PgPool) {
    let setup = r#"
        create table users (
            id serial primary key,
            name text
        );
    "#;

    test_db.execute(setup).await.unwrap();

    {
        let query = format!(
            "select * from users where name = $n{}ame;",
            QueryWithCursorPosition::cursor_marker()
        );
        test_hover_at_cursor("dollar-param", query, None, &test_db).await;
    }
    {
        let query = format!(
            "select * from users where name = :n{}ame;",
            QueryWithCursorPosition::cursor_marker()
        );
        test_hover_at_cursor("colon-param", query, None, &test_db).await;
    }
    {
        let query = format!(
            "select * from users where name = @n{}ame;",
            QueryWithCursorPosition::cursor_marker()
        );
        test_hover_at_cursor("at-param", query, None, &test_db).await;
    }
    {
        let query = format!(
            "select * from users where name = ?n{}ame;",
            QueryWithCursorPosition::cursor_marker()
        );
        test_hover_at_cursor("questionmark-param", query, None, &test_db).await;
    }
}

#[pgls_test_utils::db_test]
async fn test_function_hover_overload(test_db: PgPool) {
    let setup = r#"
        create function pick(i integer) returns integer language sql immutable as 'select i';
        create function pick(t text) returns text language sql immutable as 'select t';
    "#;

    let query = format!("select pi{}ck(1)", QueryWithCursorPosition::cursor_marker());

    test_hover_at_cursor("function_overload", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_function_hover_ambiguous_overload_falls_back(test_db: PgPool) {
    let setup = r#"
        create function amb(a integer, b text) returns integer language sql immutable as 'select 1';
        create function amb(c text, d integer) returns integer language sql immutable as 'select 1';
    "#;

    let query = format!(
        "select am{}b('1', '2')",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("function_ambiguous_overload", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_resolved_alias_in_join(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
        create table hover_orgs (id serial primary key, name text);
    "#;

    let query = format!(
        "select o.na{}me from hover_users u join hover_orgs o on o.id = u.id",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_resolved_alias_in_join",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_resolved_unqualified_in_join(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
        create table hover_orgs (id serial primary key, name text, slug text);
    "#;

    let query = format!(
        "select sl{}ug from hover_users u join hover_orgs o on o.id = u.id",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_resolved_unqualified_in_join",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_cte_column(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
    "#;

    let query = format!(
        "with c as (select id, name as label from hover_users) select lab{}el from c",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_cte", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_resolved_by_search_path(test_db: PgPool) {
    let setup = r#"
        create schema other;
        create table public.hover_users (id serial primary key, name text not null);
        create table other.hover_users (id serial primary key);
    "#;

    let query = format!(
        "select * from hover_us{}ers",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_resolved_by_search_path",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

const MIXED_CASE_TABLES: &str = r#"
    create table "MyTable" (quoted_id int);
    create table mytable (folded_id int);
    create table "a""b" (escaped_id int);
"#;

// The statements don't parse, so hover finds the tables by name instead of by reference.

#[pgls_test_utils::db_test]
async fn test_table_hover_unquoted_name_is_downcased(test_db: PgPool) {
    let query = format!(
        "select * from MyTa{}ble where",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_hover_unquoted_name_is_downcased",
        query,
        Some(MIXED_CASE_TABLES),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_quoted_name_keeps_its_case(test_db: PgPool) {
    let query = format!(
        r#"select * from "MyTa{}ble" where"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_hover_quoted_name_keeps_its_case",
        query,
        Some(MIXED_CASE_TABLES),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_table_hover_quoted_name_with_escaped_quote(test_db: PgPool) {
    let query = format!(
        r#"select * from "a""{}b" where"#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "table_hover_quoted_name_with_escaped_quote",
        query,
        Some(MIXED_CASE_TABLES),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_procedure_hover_in_call(test_db: PgPool) {
    let setup = r#"
        create procedure hover_proc(a int, b text) language sql as 'select 1';
        create procedure hover_proc(a text) language sql as 'select 1';
    "#;

    let query = format!(
        "call hover_p{}roc(1, 'x')",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("procedure_in_call", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_schema_hover_in_call(test_db: PgPool) {
    let setup = r#"
        create schema app;
        create procedure app.hover_proc(a int, b text) language sql as 'select 1';
    "#;

    let query = format!(
        "call a{}pp.hover_proc(1, 'x')",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("schema_in_call", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_procedure_hover_in_call_with_output_parameters(test_db: PgPool) {
    let setup = r#"
        create procedure hover_out(a int, out b int) language plpgsql as $$ begin b := a; end $$;
    "#;

    let query = format!(
        "call hover_o{}ut(1, null)",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "procedure_in_call_with_output_parameters",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_not_on_qualifier(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
    "#;

    let query = format!(
        "select {}u.name from hover_users u",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_not_on_qualifier", query, Some(setup), &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_on_last_part_of_quoted_name(test_db: PgPool) {
    let setup = r#"
        create table "Hover.Users" ("Id" int primary key);
    "#;

    let query = format!(
        r#"select "Hover.Users"."I{}d" from "Hover.Users""#,
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor(
        "column_on_last_part_of_quoted_name",
        query,
        Some(setup),
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_returning_old(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
    "#;

    let query = format!(
        "update hover_users set name = 'x' returning old.na{}me",
        QueryWithCursorPosition::cursor_marker()
    );

    // `old` and `new` exist since Postgres 18, and the test database can be older.
    test_hover_at_cursor_on(
        "column_returning_old",
        query,
        Some(setup),
        &test_db,
        Some(180000),
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_column_hover_returning_with_alias(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
    "#;

    let query = format!(
        "delete from hover_users returning with (old as o) o.na{}me",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor_on(
        "column_returning_with_alias",
        query,
        Some(setup),
        &test_db,
        Some(180000),
    )
    .await;
}

const MERGE_SETUP: &str = r#"
    create table hover_users (id serial primary key, name text not null);
    create table hover_posts (post_id int, title text);
"#;

/// Hovers `sql` with the cursor after `needle`.
async fn test_merge_hover(name: &str, sql: &str, needle: &str, test_db: &PgPool) {
    let position = sql.find(needle).unwrap() + needle.len();
    let query = format!(
        "{}{}{}",
        &sql[..position],
        QueryWithCursorPosition::cursor_marker(),
        &sql[position..]
    );
    test_hover_at_cursor(name, query, Some(MERGE_SETUP), test_db).await;
}

const MERGE: &str = "merge into hover_users u using hover_posts p on p.post_id = u.id \
    when matched and p.title <> u.name then update set name = p.title \
    when not matched then insert (id, name) values (p.post_id, p.title)";

#[pgls_test_utils::db_test]
async fn test_merge_hover_source_table(test_db: PgPool) {
    test_merge_hover("merge_source_table", MERGE, "using hover_po", &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_merge_hover_join_condition_column(test_db: PgPool) {
    test_merge_hover("merge_join_condition_column", MERGE, "u.i", &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_merge_hover_update_value_column(test_db: PgPool) {
    test_merge_hover("merge_update_value_column", MERGE, "name = p.ti", &test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_merge_hover_insert_value_column(test_db: PgPool) {
    test_merge_hover("merge_insert_value_column", MERGE, "values (p.po", &test_db).await;
}

/// The source `s` has a column `s`, which the qualifier `s` must not show.
const QUALIFIER_SETUP: &str = r#"
    create table hover_t (id int, name text);
    create table s (id int, title text, s date);
"#;

/// Hovers `sql` with the cursor after `needle`.
async fn test_qualifier_hover(name: &str, sql: &str, needle: &str, test_db: &PgPool) {
    let position = sql.find(needle).unwrap() + needle.len();
    let query = format!(
        "{}{}{}",
        &sql[..position],
        QueryWithCursorPosition::cursor_marker(),
        &sql[position..]
    );
    test_hover_at_cursor(name, query, Some(QUALIFIER_SETUP), test_db).await;
}

#[pgls_test_utils::db_test]
async fn test_merge_hover_update_value_qualifier(test_db: PgPool) {
    test_qualifier_hover(
        "merge_update_value_qualifier",
        "merge into hover_t using s on s.id = hover_t.id when matched then update set name = s.title",
        "name = ",
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_merge_hover_insert_value_qualifier(test_db: PgPool) {
    test_qualifier_hover(
        "merge_insert_value_qualifier",
        "merge into hover_t using s on s.id = hover_t.id \
         when not matched then insert (id, name) values (s.id, s.title)",
        "values (s.id, ",
        &test_db,
    )
    .await;
}

#[pgls_test_utils::db_test]
async fn test_update_hover_value_qualifier(test_db: PgPool) {
    test_qualifier_hover(
        "update_value_qualifier",
        "update hover_t set name = s.title from s where s.id = hover_t.id",
        "name = ",
        &test_db,
    )
    .await;
}

/// A whole item of ORDER BY, GROUP BY and PARTITION BY is the column that it resolves to. It can
/// also be an output column of the query, which isn't a column of any table, whatever its name.
#[pgls_test_utils::db_test]
async fn hover_on_sort_and_group_keys(test_db: PgPool) {
    let setup = r#"
        create table orders (id int primary key, größe int, placed_at timestamptz);
        create table customers (id int primary key, name text);
        create view shipped as select 1 as total;
    "#;
    test_db.execute(setup).await.unwrap();
    let cursor = QueryWithCursorPosition::cursor_marker();

    for (name, query) in [
        ("order_by", "select id from orders order by pla{}ced_at"),
        (
            "order_by_selected",
            "select placed_at from orders order by pla{}ced_at",
        ),
        (
            "group_by_selected",
            "select placed_at from orders group by pla{}ced_at",
        ),
        (
            "order_by_qualified",
            "select o.id from orders o join customers c on true order by c.name, o.pla{}ced_at desc",
        ),
        (
            "order_by_multibyte",
            "select '😀' from orders order by grö{}ße",
        ),
        (
            "group_by",
            "select count(*) from orders o group by o.id, o.pla{}ced_at",
        ),
        (
            "partition_by",
            "select row_number() over (partition by pla{}ced_at) from orders",
        ),
        (
            "window_order_by",
            "select row_number() over (order by pla{}ced_at) from orders",
        ),
        (
            "order_by_cte_column",
            "with r as (select id as x from orders) select * from r order by {}x",
        ),
        (
            "order_by_output_name",
            "select id as total from orders order by to{}tal",
        ),
        (
            "order_by_qualifier",
            "select id from orders order by ord{}ers.id",
        ),
    ] {
        let query = query.replace("{}", &cursor.to_string());
        test_hover_at_cursor(&format!("sort_key_{name}"), query, None, &test_db).await;
    }
}

#[pgls_test_utils::db_test]
async fn test_column_hover_cte_column_list(test_db: PgPool) {
    let setup = r#"
        create table hover_users (id serial primary key, name text not null);
    "#;

    let query = format!(
        "with c(label) as (select name from hover_users) select lab{}el from c",
        QueryWithCursorPosition::cursor_marker()
    );

    test_hover_at_cursor("column_cte_column_list", query, Some(setup), &test_db).await;
}

/// What hovering over the cursor in `query` shows, by name only, with the explicit `search_path`.
fn hover_by_name(snapshot: &Snapshot, query: &str, search_path: &[&str]) -> Vec<String> {
    let (position, sql) = QueryWithCursorPosition::from(query).get_text_and_position();
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(&sql, None).unwrap();
    let search_path: Vec<String> = search_path.iter().map(|s| (*s).to_owned()).collect();
    on_hover(OnHoverParams {
        position: TextSize::new(position as u32),
        snapshot,
        stmt_sql: &sql,
        ts_tree: &tree,
        references: &[],
        function: None,
        catalog: None,
        search_path: &search_path,
        sizes: &AskedSizes::default(),
    })
    .unwrap_or_default()
}

/// The schemas of `blocks` in their order, from headlines like `` **`tenant_1.orders` ``, each
/// once if it repeats.
fn schemas_of(blocks: &[String]) -> Vec<&str> {
    let mut schemas: Vec<&str> = blocks
        .iter()
        .filter_map(|block| block.strip_prefix("**`")?.split('.').next())
        .collect();
    schemas.dedup();
    schemas
}

/// The search path always has `pg_catalog`, so its columns come before those of
/// `information_schema`.
#[pgls_test_utils::db_test]
async fn shows_columns_of_the_catalog_first(test_db: PgPool) {
    let snapshot = Snapshot::load(&test_db).await.unwrap();
    let marker = QueryWithCursorPosition::cursor_marker();
    let blocks = hover_by_name(&snapshot, &format!("select rel{marker}name"), &[]);
    assert!(
        blocks[0].starts_with("**`pg_catalog.pg_class.relname`"),
        "{blocks:?}"
    );
}

/// A table, column or function that every tenant's schema has shows the most relevant matches and
/// the number of the others.
#[pgls_test_utils::db_test]
async fn limits_the_matches_of_an_ambiguous_name(test_db: PgPool) {
    let marker = QueryWithCursorPosition::cursor_marker();
    let add_tenant = |schema: String| {
        format!(
            "create schema if not exists {schema};
            create table {schema}.orders (id int, note text);
            create function {schema}.tally(a int) returns int language sql as 'select 1';
            create function {schema}.tally(a text) returns int language sql as 'select 1';"
        )
    };
    let queries = [
        format!("select * from or{marker}ders"),
        format!("select no{marker}te from orders"),
        format!("select ta{marker}lly(1)"),
    ];

    let tenants = (0..10).map(|n| add_tenant(format!("tenant_{n}")));
    test_db
        .execute(sqlx::AssertSqlSafe(tenants.collect::<String>()))
        .await
        .unwrap();
    let snapshot = Snapshot::load(&test_db).await.unwrap();
    for query in &queries {
        let blocks = hover_by_name(&snapshot, query, &["tenant_7"]);
        assert_eq!(schemas_of(&blocks).len(), 10, "{query}");
        assert!(!blocks.iter().any(|block| block.starts_with("...")));
        // Up to the limit, the search path doesn't change the order.
        assert_eq!(blocks, hover_by_name(&snapshot, query, &[]), "{query}");
    }

    let tenants = (10..20).map(|n| add_tenant(format!("tenant_{n}")));
    test_db
        .execute(sqlx::AssertSqlSafe(tenants.collect::<String>()))
        .await
        .unwrap();
    let snapshot = Snapshot::load(&test_db).await.unwrap();
    for (query, hidden) in queries.iter().zip([10, 10, 20]) {
        let blocks = hover_by_name(&snapshot, query, &["tenant_7", "tenant_1[89]"]);
        let mut schemas = schemas_of(&blocks);
        // The schemas that a pattern matches are in the order of the snapshot.
        schemas[1..3].sort_unstable();
        assert_eq!(
            schemas,
            [
                "tenant_7",
                "tenant_18",
                "tenant_19",
                "tenant_0",
                "tenant_1",
                "tenant_10",
                "tenant_11",
                "tenant_12",
                "tenant_13",
                "tenant_14",
            ],
            "{query}"
        );
        assert_eq!(
            blocks.last().map(String::as_str),
            Some(format!("... +{hidden} more with this name").as_str()),
            "{query}"
        );
    }
}
