use std::sync::Arc;

use pgls_catalog::{Function, FunctionArg, FunctionArgs, PostgresType, ProcKind, Snapshot};

use super::*;
use pgls_catalog::{Catalog, CatalogBase};

fn schema(name: &str) -> pgls_catalog::Schema {
    pgls_catalog::Schema {
        name: name.into(),
        ..Default::default()
    }
}

fn type_(id: i64, schema: &str, name: &str, attributes: &[(&str, i64)]) -> PostgresType {
    PostgresType {
        id,
        schema: schema.into(),
        name: name.into(),
        attributes: pgls_catalog::TypeAttributes {
            attrs: attributes
                .iter()
                .map(|(name, type_id)| pgls_catalog::PostgresTypeAttribute {
                    name: (*name).into(),
                    type_id: *type_id,
                })
                .collect(),
        },
        ..Default::default()
    }
}

fn function(name: &str, kind: ProcKind, modes: &[&str], defaults: usize) -> Function {
    let args = modes
        .iter()
        .enumerate()
        .map(|(i, mode)| FunctionArg {
            mode: (*mode).into(),
            name: String::new(),
            type_id: 25,
            has_default: Some(i + defaults >= modes.len()),
        })
        .collect();
    Function {
        schema: "pg_catalog".into(),
        name: name.into(),
        kind,
        args: FunctionArgs { args },
        ..Default::default()
    }
}

/// A database with a few builtins, the tables `users (id, name)` and `posts (id, user_id,
/// title)`, the composite type `address (street, city)`, and the enum `mood`.
pub(super) fn database() -> Arc<CatalogBase> {
    const INT8: i64 = 20;
    const TEXT: i64 = 25;
    let mut types: Vec<PostgresType> = [
        (16, "bool"),
        (INT8, "int8"),
        (23, "int4"),
        (TEXT, "text"),
        (701, "float8"),
        (1043, "varchar"),
        (1082, "date"),
        (1184, "timestamptz"),
        (1700, "numeric"),
        (2205, "regclass"),
        (2249, "record"),
    ]
    .into_iter()
    .map(|(id, name)| type_(id, "pg_catalog", name, &[]))
    .collect();
    types.push(type_(
        9001,
        "public",
        "users",
        &[("id", INT8), ("name", TEXT)],
    ));
    types.push(type_(
        9002,
        "public",
        "posts",
        &[("id", INT8), ("user_id", INT8), ("title", TEXT)],
    ));
    types.push(type_(
        9003,
        "public",
        "address",
        &[("street", TEXT), ("city", TEXT)],
    ));
    types.push(type_(9004, "public", "mood", &[]));

    let tables = [(1, "users"), (2, "posts")]
        .into_iter()
        .map(|(id, name)| pgls_catalog::Table {
            id,
            schema: "public".into(),
            name: name.into(),
            ..Default::default()
        })
        .collect();

    let functions = vec![
        function("count", ProcKind::Aggregate, &[], 0),
        function("count", ProcKind::Aggregate, &["in"], 0),
        function("upper", ProcKind::Function, &["in"], 0),
        function("lower", ProcKind::Function, &["in"], 0),
        function("max", ProcKind::Aggregate, &["in"], 0),
        function("now", ProcKind::Function, &[], 0),
        function("generate_series", ProcKind::Function, &["in", "in"], 0),
        function(
            "generate_series",
            ProcKind::Function,
            &["in", "in", "in"],
            0,
        ),
        function("concat", ProcKind::Function, &["variadic"], 0),
        function("round", ProcKind::Function, &["in", "in"], 1),
    ];

    let cache = Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        tables,
        types,
        functions,
        ..Default::default()
    };
    Arc::new(CatalogBase::new(Arc::new(cache)))
}

/// [`database`] on a server of this version.
fn database_of_version(version_num: i64) -> Arc<CatalogBase> {
    let mut snapshot = database().snapshot().as_ref().clone();
    snapshot.version.version_num = Some(version_num);
    Arc::new(CatalogBase::new(Arc::new(snapshot)))
}

const SEARCH_PATH: &[&str] = &["public"];

fn search_path() -> Vec<String> {
    SEARCH_PATH.iter().map(|s| s.to_string()).collect()
}

/// Applies `setup` to the catalog, then resolves `sql`.
fn resolve_after(setup: &str, sql: &str, function: Option<&FunctionContext>) -> Resolution {
    let search_path = search_path();
    let mut catalog = Catalog::from_base(database());
    if !setup.is_empty() {
        for stmt in pgls_query::parse(setup).expect("valid setup").stmts() {
            crate::apply_resolved(&mut catalog, stmt, &search_path);
        }
    }
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("a single statement");
    resolve(ResolveParams {
        stmt: &stmt,
        catalog: &catalog,
        search_path: &search_path,
        function,
        transition_tables: None,
        sql: Some(sql),
        collect_references: false,
        collect_lookups: false,
    })
}

fn findings(sql: &str) -> Vec<FindingKind> {
    findings_after("", sql)
}

fn findings_after(setup: &str, sql: &str) -> Vec<FindingKind> {
    resolve_after(setup, sql, None)
        .findings
        .into_iter()
        .map(|finding| finding.kind)
        .collect()
}

#[track_caller]
fn assert_valid(sql: &str) {
    assert_eq!(findings(sql), [], "{sql}");
}

fn unknown_column(relation: Option<&str>, column: &str) -> FindingKind {
    FindingKind::UnknownColumn {
        relation: relation.map(str::to_owned),
        column: column.into(),
    }
}

#[test]
fn relations_and_schemas() {
    assert_eq!(
        findings("select * from nope"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
    assert_eq!(
        findings("select * from nope.users"),
        [FindingKind::UnknownSchema {
            name: "nope".into()
        }]
    );
    assert_valid("select * from public.users");
}

#[test]
fn spans_cover_the_reference() {
    let resolution = resolve_after("", "select * from public.nope", None);
    let span = resolution.findings[0].span.unwrap();
    assert_eq!(
        &"select * from public.nope"[usize::from(span.start())..usize::from(span.end())],
        "public.nope"
    );
}

#[test]
fn spans_cover_non_ascii_names() {
    let sql = "select größe from users";
    let resolution = resolve_after("", sql, None);
    assert_eq!(
        resolution
            .findings
            .iter()
            .map(|finding| &sql[finding.span.unwrap()])
            .collect::<Vec<_>>(),
        ["größe"]
    );
}

#[test]
fn columns() {
    assert_eq!(
        findings("select email from users"),
        [unknown_column(None, "email")]
    );
    assert_eq!(
        findings("select u.email from users u"),
        [unknown_column(Some("u"), "email")]
    );
    assert_eq!(
        findings("select users.id from users u"),
        [FindingKind::MissingFromClauseEntry {
            name: "users".into()
        }]
    );
    assert_eq!(
        findings("select public.users.nope from users"),
        [unknown_column(Some("public.users"), "nope")]
    );
    assert_valid("select id, name, users.id, public.users.id from users");
    assert_valid("select ctid, xmin, u.tableoid from users u");
    // Whole-row references and functional notation.
    assert_valid("select u, count(u), name(u) from users u");
    // Aliased column lists.
    assert_valid("select u.a, u.name from users as u(a)");
}

#[test]
fn ambiguity() {
    assert_eq!(
        findings("select id from users join posts on posts.user_id = users.id"),
        [FindingKind::AmbiguousColumn {
            column: "id".into(),
            candidates: vec!["users".into(), "posts".into()],
        }]
    );
    assert_valid("select id from users join posts using (id)");
    assert_valid("select id from users natural join posts");
    assert_valid("select j.id from users join posts using (id) as j");
    // The inner level shadows the outer one.
    assert_valid("select (select id from posts limit 1) from users");
    // Non-lateral subqueries don't see their siblings.
    assert_valid("select * from users, (select id from posts) as s");
}

#[test]
fn scopes() {
    assert_valid("select s.x from users cross join lateral (select users.id as x) as s");
    assert_valid(
        "select 1 from users o where exists (select 1 from posts a join posts b on a.id = o.id)",
    );
    assert_valid(
        "select * from users u where u.id in (select user_id from posts where posts.user_id = u.id)",
    );
    assert_eq!(
        findings("select * from users where exists (select 1 from posts where nope = 1)"),
        [unknown_column(None, "nope")]
    );
    // Output names are visible to ORDER BY and GROUP BY, but not to WHERE.
    assert_valid("select id as x from users order by x");
    assert_valid("select id as x from users group by rollup(x)");
    assert_valid("select upper(name) from users order by upper");
    assert_eq!(
        findings("select id as x from users where x = 1"),
        [unknown_column(None, "x")]
    );
    // Subquery columns.
    assert_valid(
        "select q.id, q.upper, q.x from (select users.*, upper(name), 1 as x from users) q",
    );
    assert_eq!(
        findings("select q.nope from (select id from users) q"),
        [unknown_column(Some("q"), "nope")]
    );
    // Subqueries in unusual places.
    assert_valid("select greatest((select id from users limit 1), 0)");
    assert_valid("select 1 from users order by (select max(id) from posts)");
}

#[test]
fn ctes() {
    assert_valid("with c as (select 1 as id) select id from c");
    assert_valid("with c(a) as (select 1 as x, 2 as y) select a, y from c");
    assert_eq!(
        findings("with c as (select 1 as id) select nope from c"),
        [unknown_column(None, "nope")]
    );
    assert_valid("with c as (select 1 as id) insert into users select id, 'x' from c");
    assert_valid("with c as (select 1 as id) update users set id = c.id from c");
    assert_valid("with c as (select 1 as id) delete from users using c where users.id = c.id");
    assert_valid("with d as (delete from users returning id) select id from d");
    assert_valid(
        "select * from (with recursive r(n) as (select 1 union all select n + 1 from r where n < 2) select n from r) as q",
    );
    assert_valid(
        "with recursive c(n) as (select 1 union all select n + 1 from c where n < 2) search depth first by n set ord select ord from c",
    );
    // The recursive term sees the columns of the non-recursive term.
    assert_eq!(
        findings(
            "with recursive c(n) as (select 1 union all select nope from c where n < 2) select n from c"
        ),
        [unknown_column(None, "nope")]
    );
    assert_valid(
        "with recursive c as (select 1 as n union all select n + 1 from c where n < 2) select n from c",
    );
}

#[test]
fn search_and_cycle_add_columns_to_ctes() {
    let cte = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 2)";
    assert_eq!(
        findings(&format!(
            "{cte} search depth first by n set ord select n, ord, nope from c"
        )),
        [unknown_column(None, "nope")]
    );
    assert_eq!(
        findings(&format!(
            "{cte} cycle n set is_cycle using path select n, is_cycle, path, nope from c"
        )),
        [unknown_column(None, "nope")]
    );
    // The added columns come after the CTE's own, the sequence column first.
    let parsed = pgls_query::parse(&format!(
        "{cte} search breadth first by n set ord cycle n set is_cycle using path select * from c as x(a)"
    ))
    .expect("valid sql");
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    let catalog = Catalog::from_base(database());
    assert_eq!(
        query_columns(&query, &catalog, &search_path(), None).map(|columns| columns
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>()),
        Some(vec![
            "a".to_owned(),
            "ord".to_owned(),
            "is_cycle".to_owned(),
            "path".to_owned()
        ])
    );
}

#[test]
fn search_and_cycle_columns_have_types() {
    let catalog = Catalog::from_base(database());
    let types = |sql: &str| {
        let parsed = pgls_query::parse(sql).expect("valid sql");
        let query = pgls_query::protobuf::Node {
            node: parsed.stmts().first().map(|node| (**node).clone()),
        };
        query_columns(&query, &catalog, &search_path(), None)
            .expect("known columns")
            .into_iter()
            .map(|column| column.ty)
            .collect::<Vec<_>>()
    };
    let named = |name| {
        catalog
            .builtin_type(name)
            .map(pgls_catalog::typing::Type::Named)
    };
    let cte = "with recursive c(n) as (select 1 union all select n + 1 from c where n < 2)";
    assert_eq!(
        types(&format!(
            "{cte} search breadth first by n set ord select ord from c"
        )),
        [named("record")]
    );
    assert_eq!(
        types(&format!(
            "{cte} search depth first by n set ord select ord from c"
        )),
        [named("_record")]
    );
    assert_eq!(
        types(&format!(
            "{cte} cycle n set is_cycle using path select is_cycle, path from c"
        )),
        [named("bool"), named("_record")]
    );
    assert_eq!(
        types(&format!(
            "{cte} cycle n set is_cycle to 'Y' default 'N' using path select is_cycle from c"
        )),
        [named("text")]
    );
    // The reference in the recursive term has the added columns too.
    assert_eq!(
        findings(
            "with recursive c(n) as (select 1 union all select n + 1 from c where ord is not null) \
             search depth first by n set ord select n from c"
        ),
        []
    );
}

#[test]
fn functions() {
    assert_eq!(
        findings("select nope()"),
        [FindingKind::UnknownFunction {
            schema: None,
            name: "nope".into(),
            arg_count: 0,
            name_exists: false
        }]
    );
    assert_eq!(
        findings("select upper('a', 'b')"),
        [FindingKind::UnknownFunction {
            schema: None,
            name: "upper".into(),
            arg_count: 2,
            name_exists: true
        }]
    );
    assert_valid("select count(*), count(id) from users");
    assert_valid("select concat('a', 'b', 'c'), round(1), round(1, 2)");
    assert_valid("select extract(year from now()), trim(' x '), substring('x' from 1)");
    assert_valid("select now() at time zone 'utc', position('a' in 'abc')");
    assert_valid("select coalesce(1, 2), nullif(1, 2), greatest(1, 2), current_date");
    assert_valid("select g from generate_series(1, 3) g");
    assert_valid("select r.ordinality from generate_series(1, 2) with ordinality as r");
    assert_valid("select generate_series.generate_series from generate_series(1, 2)");
}

#[test]
fn types() {
    assert_valid(
        "select 1::int, 'x'::varchar(10), now()::timestamp with time zone, 1::double precision, '{}'::int[], 1::numeric(10, 2)",
    );
    assert_valid("select null::address, null::users");
    assert_eq!(
        findings("select null::nope"),
        [FindingKind::UnknownType {
            schema: None,
            name: "nope".into()
        }]
    );
}

#[test]
fn catalog_qualified_names() {
    // `catalog.schema.name`, where Postgres only accepts the current database as the catalog.
    assert_valid("select db.pg_catalog.upper('a'), null::db.public.address");
    assert_eq!(
        findings("select db.public.nope()"),
        [FindingKind::UnknownFunction {
            schema: Some("public".into()),
            name: "nope".into(),
            arg_count: 0,
            name_exists: false
        }]
    );
    assert_eq!(
        findings("select null::db.public.nope"),
        [FindingKind::UnknownType {
            schema: Some("public".into()),
            name: "nope".into()
        }]
    );
}

#[test]
fn inserts() {
    assert_valid("insert into users (id) values (1)");
    assert_valid("insert into users (id) values (default)");
    assert_valid("insert into users (id) overriding system value values (1)");
    assert_valid("insert into users values (1)");
    assert_valid("insert into users select * from users");
    assert_valid("insert into users (id, name) select id, name from users union select 1, 'a'");
    assert_valid(
        "insert into users values (1, 'x') on conflict (id) do update set name = excluded.name",
    );
    assert_valid("insert into users as u values (1, 'x') returning u.id, name");
    assert_eq!(
        findings("insert into users (id, name) values (1)"),
        [FindingKind::InsertColumnMismatch {
            expected: 2,
            found: 1
        }]
    );
    assert_eq!(
        findings("insert into users values (1, 'a', 'b')"),
        [FindingKind::InsertColumnMismatch {
            expected: 2,
            found: 3
        }]
    );
    assert_eq!(
        findings("insert into users (id, nope) values (1, 2)"),
        [unknown_column(Some("users"), "nope")]
    );
}

#[test]
fn generated_columns() {
    let setup = "create table items (price int, total int generated always as (price * 2) stored);
        create table src (price int, total int);
        create table one (price int)";
    let spans = |sql: &str| {
        resolve_after(setup, sql, None)
            .findings
            .into_iter()
            .map(|finding| {
                assert!(matches!(
                    finding.kind,
                    FindingKind::GeneratedColumnAssignment { .. }
                ));
                sql[finding.span.unwrap()].to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        spans("insert into items (price, total) values (1, 2)"),
        ["total"]
    );
    assert_eq!(spans("insert into items values (1, 2)"), ["2"]);
    assert_eq!(spans("insert into items select 1, 2"), ["2"]);
    // A `*` assigns the columns it expands to.
    assert_eq!(spans("insert into items select * from src"), ["*"]);
    assert_eq!(spans("insert into items select src.* from src"), ["src.*"]);
    assert_eq!(spans("insert into items select *, 2 from one"), ["2"]);
    assert_eq!(
        spans("insert into items select 1, one.* from one"),
        ["one.*"]
    );
    assert_eq!(
        spans("insert into items select * from one"),
        [] as [&str; 0]
    );
    assert_eq!(spans("update items set price = 1, total = 2"), ["total"]);
    assert_eq!(
        spans("insert into items (total[1]) values (2)"),
        [] as [&str; 0]
    );
    assert_eq!(
        spans("update items set (price, total) = (1, default)"),
        [] as [&str; 0]
    );
    // The actions of MERGE.
    assert_eq!(
        spans(
            "merge into items i using src s on s.price = i.price \
             when matched then update set total = s.total \
             when not matched then insert (price, total) values (s.price, s.total)"
        ),
        ["total", "total"]
    );
    assert_eq!(
        spans(
            "merge into items i using src s on s.price = i.price \
             when not matched then insert values (s.price, s.total)"
        ),
        ["s.total"]
    );
    assert_eq!(
        spans(
            "merge into items i using src s on s.price = i.price \
             when matched then update set total = default \
             when not matched then insert values (s.price, default) \
             when not matched by source then delete"
        ),
        [] as [&str; 0]
    );
}

#[test]
fn identity_columns_in_merge() {
    let setup = "create table users (id int generated always as identity, name text);
        create table src (id int, name text)";
    let spans = |sql: &str| {
        resolve_after(setup, sql, None)
            .findings
            .into_iter()
            .map(|finding| {
                assert!(matches!(
                    finding.kind,
                    FindingKind::GeneratedColumnAssignment { identity: true, .. }
                ));
                sql[finding.span.unwrap()].to_owned()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        spans(
            "merge into users u using src s on s.id = u.id \
             when not matched then insert (id, name) values (s.id, s.name)"
        ),
        ["id"]
    );
    // `OVERRIDING` doesn't apply to the UPDATE action.
    assert_eq!(
        spans(
            "merge into users u using src s on s.id = u.id \
             when matched then update set id = s.id \
             when not matched then insert (id, name) overriding system value values (s.id, s.name)"
        ),
        ["id"]
    );
    assert_eq!(
        spans(
            "merge into users u using src s on s.id = u.id \
             when not matched then insert (id, name) overriding user value values (s.id, s.name)"
        ),
        [] as [&str; 0]
    );
    assert_eq!(
        spans(
            "merge into users u using src s on s.id = u.id \
             when not matched then insert (id, name) values (default, s.name)"
        ),
        [] as [&str; 0]
    );
    assert_eq!(
        spans(
            "merge into users u using src s on s.id = u.id \
             when not matched then insert default values"
        ),
        [] as [&str; 0]
    );
}

#[test]
fn updates_and_deletes() {
    assert_valid(
        "update users set name = posts.title from posts where posts.user_id = users.id returning users.*",
    );
    assert_valid("update users set (id, name) = (select id, title from posts limit 1)");
    assert_eq!(
        findings("update users set nope = 1"),
        [unknown_column(Some("users"), "nope")]
    );
    assert_eq!(
        findings("delete from users where nope = 1"),
        [unknown_column(None, "nope")]
    );
}

#[test]
fn merge() {
    let source = "merge into users u using posts p on p.user_id = u.id";
    assert_valid(&format!(
        "{source} when matched and p.title <> u.name then update set name = p.title \
         when matched then delete \
         when not matched by source and u.id > 0 then update set name = u.name \
         when not matched by target and p.title is null then do nothing \
         when not matched then insert (id, name) values (p.user_id, p.title)"
    ));
    assert_valid(&format!(
        "{source} when not matched then insert default values"
    ));
    assert_valid(&format!(
        "{source} when not matched then insert values (p.user_id, default)"
    ));
    // The target and the join condition.
    assert_eq!(
        findings("merge into nope using posts on true when matched then delete"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
    assert_eq!(
        findings("merge into users u using posts p on p.nope = u.id when matched then delete"),
        [unknown_column(Some("p"), "nope")]
    );
    assert_eq!(
        findings("merge into users using posts on id = 1 when matched then delete"),
        [FindingKind::AmbiguousColumn {
            column: "id".into(),
            candidates: vec!["users".into(), "posts".into()],
        }]
    );
    // UPDATE and INSERT target columns of the target.
    assert_eq!(
        findings(&format!("{source} when matched then update set nope = 1")),
        [unknown_column(Some("u"), "nope")]
    );
    assert_eq!(
        findings(&format!(
            "{source} when not matched then insert (nope) values (1)"
        )),
        [unknown_column(Some("u"), "nope")]
    );
    assert_eq!(
        findings(&format!(
            "{source} when not matched then insert (id) values (1, 'x')"
        )),
        [FindingKind::InsertColumnMismatch {
            expected: 1,
            found: 2
        }]
    );
    // `NOT MATCHED [BY TARGET]` only sees the source, `NOT MATCHED BY SOURCE` only the target.
    assert_eq!(
        findings(&format!(
            "{source} when not matched then insert (id) values (u.id)"
        )),
        [FindingKind::MissingFromClauseEntry { name: "u".into() }]
    );
    assert_eq!(
        findings(&format!(
            "{source} when not matched by source and p.id = 1 then delete"
        )),
        [FindingKind::MissingFromClauseEntry { name: "p".into() }]
    );
    assert_eq!(
        findings(&format!(
            "{source} when not matched by source then update set name = title"
        )),
        [unknown_column(None, "title")]
    );
    // It hides only the top-level source: the items of a join without an alias stay reachable
    // by name, but not for unqualified columns. A join alias hides them too.
    let join = "merge into users u using posts p join posts p2 on p.id = p2.id on p.user_id = u.id";
    assert_valid(&format!(
        "{join} when not matched by source and p.id is null and p2.title is null then delete"
    ));
    assert_eq!(
        findings(&format!(
            "{join} when not matched by source and title is null then delete"
        )),
        [unknown_column(None, "title")]
    );
    let join = "merge into users u using (posts p join users x on p.user_id = x.id) j \
                on j.user_id = u.id";
    assert_eq!(
        findings(&format!(
            "{join} when not matched by source and j.title is null then delete"
        )),
        [FindingKind::MissingFromClauseEntry { name: "j".into() }]
    );
    assert_eq!(
        findings(&format!(
            "{join} when not matched by source and p.title is null then delete"
        )),
        [FindingKind::MissingFromClauseEntry { name: "p".into() }]
    );
    // A source subquery and a CTE.
    assert_valid(
        "with c as (select 1 as id) merge into users using c on c.id = users.id \
         when not matched then insert (id) values (c.id)",
    );
    assert_eq!(
        findings(
            "merge into users using (select 1 as x) s on s.x = users.id \
             when not matched then insert (id) values (s.nope)"
        ),
        [unknown_column(Some("s"), "nope")]
    );
    // RETURNING sees the source and the target, and `merge_action()`.
    assert_valid(&format!(
        "{source} when matched then delete returning merge_action(), p.title, u.name, old.id"
    ));
    assert_eq!(
        findings(&format!("{source} when matched then delete returning nope")),
        [unknown_column(None, "nope")]
    );
}

/// Before Postgres 17, `merge_action()` is an ordinary function call, of any type.
#[test]
fn merge_action_is_a_function_call_before_postgres_17() {
    let search_path = search_path();
    let stmt = pgls_query::parse("select merge_action()")
        .unwrap()
        .into_root()
        .unwrap();
    let node = pgls_query::protobuf::Node { node: Some(stmt) };
    for (version, typed) in [(150000, false), (160000, false), (170000, true)] {
        let catalog = Catalog::from_base(database_of_version(version));
        let columns = query_columns(&node, &catalog, &search_path, None).unwrap();
        assert_eq!(columns[0].ty.is_some(), typed, "{version}");
    }
}

#[test]
fn merge_returning_star_expands_the_source_first() {
    let search_path = search_path();
    let catalog = Catalog::from_base(database());
    let stmt = pgls_query::parse(
        "merge into users u using posts p on p.user_id = u.id when matched then delete returning *",
    )
    .unwrap()
    .into_root()
    .unwrap();
    let node = pgls_query::protobuf::Node { node: Some(stmt) };
    let columns = query_columns(&node, &catalog, &search_path, None).unwrap();
    let names = columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["id", "user_id", "title", "id", "name"]);
}

#[test]
fn invalid_merge() {
    let invalid = |error| [FindingKind::InvalidMerge(error)];
    assert_eq!(
        findings(
            "with recursive c as (select 1 as id) merge into users using c on c.id = users.id \
             when matched then delete"
        ),
        invalid(MergeError::RecursiveWith)
    );
    // Only the first unreachable clause, and only after one of the same kind.
    assert_eq!(
        findings(
            "merge into users using posts on posts.user_id = users.id \
             when not matched then do nothing when matched then delete \
             when not matched and true then do nothing when matched then delete"
        ),
        invalid(MergeError::UnreachableWhen)
    );
    assert_valid(
        "merge into users using posts on posts.user_id = users.id \
         when matched and posts.id > 0 then delete when matched then do nothing \
         when not matched by source then delete when not matched then do nothing",
    );
    // The names of the target and the source, aliased or not.
    for sql in [
        "merge into users using users on true when matched then delete",
        "merge into users u using posts u on true when matched then delete",
        "merge into users using (select 1 as id) users on true when matched then delete",
        "merge into users using posts join posts p using (id) as users on true when matched then delete",
        "merge into users using (posts join posts p using (id)) as users on true when matched then delete",
    ] {
        let name = if sql.contains(" u ") { "u" } else { "users" };
        assert_eq!(
            findings(sql),
            invalid(MergeError::DuplicateName { name: name.into() }),
            "{sql}"
        );
    }
    assert_valid("merge into users u using users on true when matched then delete");
    assert_valid("merge into users using (select 1 as id) on true when matched then delete");
    // `merge_action()` is only allowed in the RETURNING list of MERGE and its subqueries.
    assert_valid(
        "merge into users using posts on true when matched then delete \
         returning merge_action(), (select merge_action())",
    );
    for sql in [
        "select merge_action()",
        "update users set name = 'x' returning merge_action()",
        "merge into users using posts on true when matched and merge_action() = 'x' then delete",
        "merge into users using posts on true when matched then update set name = merge_action()",
    ] {
        assert_eq!(
            findings(sql),
            invalid(MergeError::MergeActionOutsideReturning),
            "{sql}"
        );
    }
    // Before Postgres 17, it is an ordinary function call, e.g. of `public.merge_action()`.
    for version in [150000, 160000] {
        let search_path = search_path();
        let catalog = Catalog::from_base(database_of_version(version));
        let stmt = pgls_query::parse("select merge_action()")
            .unwrap()
            .into_root()
            .unwrap();
        let resolution = resolve(ResolveParams {
            stmt: &stmt,
            catalog: &catalog,
            search_path: &search_path,
            function: None,
            transition_tables: None,
            sql: None,
            collect_references: false,
            collect_lookups: false,
        });
        assert_eq!(resolution.findings, [], "{version}");
    }
}

#[test]
fn returning_old_and_new() {
    // Postgres 18 adds `old` and `new`; the snapshot here has no server version.
    assert_valid("update users set name = 'x' returning old.name, new.name, old.*");
    assert_eq!(
        findings("delete from users returning old.nope"),
        [unknown_column(Some("old"), "nope")]
    );
    // A FROM item named `old` hides the alias.
    assert_valid("update users set name = old.title from posts as old returning old.title");
    // Only reachable by name: `*` and unqualified columns don't see them twice.
    assert_valid("insert into users values (1, 'x') returning name");
}

#[test]
fn names_of_sql_json_and_xml_expressions() {
    assert_valid(
        "select json_object, json_array, json_arrayagg, xmlconcat, xmlserialize from (select json_object('a': 1), json_array(1), json_arrayagg(1), xmlconcat(null), xmlserialize(content null as text)) s",
    );
    assert_eq!(
        findings("select nope from (select json_object('a': 1), xmlconcat(null)) s"),
        [unknown_column(None, "nope")]
    );
}

/// The output column names of a query.
fn star_output_names(sql: &str) -> Option<Vec<String>> {
    let catalog = Catalog::from_base(database());
    let parsed = pgls_query::parse(sql).expect("valid sql");
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    query_columns(&query, &catalog, &search_path(), None)
        .map(|columns| columns.into_iter().map(|column| column.name).collect())
}

#[test]
fn joins_that_merge_columns_have_known_output_columns() {
    // The merged columns come first, then the other columns of each side.
    assert_eq!(
        star_output_names("select * from users join posts using (id)"),
        Some(vec![
            "id".into(),
            "name".into(),
            "user_id".into(),
            "title".into()
        ])
    );
    assert_eq!(
        star_output_names("select * from users natural join posts"),
        Some(vec![
            "id".into(),
            "name".into(),
            "user_id".into(),
            "title".into()
        ])
    );
    // A FROM item after the join keeps its own columns, even one with a merged name.
    assert_eq!(
        star_output_names("select * from users join posts using (id), users u2"),
        Some(vec![
            "id".into(),
            "name".into(),
            "user_id".into(),
            "title".into(),
            "id".into(),
            "name".into()
        ])
    );
    // The alias of a join sees its columns.
    assert_eq!(
        findings("select j.title, j.nope from (users join posts using (id)) j"),
        [unknown_column(Some("j"), "nope")]
    );
    assert_eq!(
        findings("select title, nope from (select * from users natural join posts) s"),
        [unknown_column(None, "nope")]
    );
}

#[test]
fn natural_joins_merge_the_columns_both_sides_have() {
    assert_eq!(
        findings("select nme from users natural join posts"),
        [unknown_column(None, "nme")]
    );
    // The merged column is not ambiguous, and both sides can still be qualified.
    assert_valid("select id, name, title, users.id, posts.id from users natural join posts");
    let setup = "create table people (id int8, name text, age int8);";
    assert_eq!(
        findings_after(
            setup,
            "select id, name, age, nope from users natural join people"
        ),
        [unknown_column(None, "nope")]
    );
    // With `USING`, a name that both sides have but that isn't merged is ambiguous.
    assert_eq!(
        findings_after(setup, "select id, name from users join people using (id)"),
        [FindingKind::AmbiguousColumn {
            column: "name".into(),
            candidates: vec!["users".into(), "people".into()],
        }]
    );
    // Nested natural joins.
    assert_eq!(
        findings_after(
            setup,
            "select id, name, user_id, age, nope from users natural join people natural join posts"
        ),
        [unknown_column(None, "nope")]
    );
    // The columns of a natural join have types, the merged ones their common type.
    let catalog = Catalog::from_base(database());
    let parsed = pgls_query::parse("select id, title from users natural join posts").unwrap();
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    let types: Vec<_> = query_columns(&query, &catalog, &search_path(), None)
        .expect("known columns")
        .into_iter()
        .map(|column| column.ty)
        .collect();
    let builtin = |name| {
        catalog
            .type_(Some("pg_catalog"), name, &[])
            .found()
            .and_then(|info| info.id)
            .map(pgls_catalog::typing::Type::Named)
    };
    assert_eq!(types, [builtin("int8"), builtin("text")]);
    // A column that an inner join merged keeps its type in the outer one.
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse(setup).unwrap().stmts() {
        crate::apply_resolved(&mut catalog, stmt, &search_path());
    }
    let parsed =
        pgls_query::parse("select name from users natural join people natural join posts").unwrap();
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    let types: Vec<_> = query_columns(&query, &catalog, &search_path(), None)
        .expect("known columns")
        .into_iter()
        .map(|column| column.ty)
        .collect();
    assert_eq!(types, [builtin("text")]);
    // If the columns of a side are unknown, so are the merged ones.
    assert_eq!(
        findings("select nme from users natural join nope"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
}

#[test]
fn merged_columns_are_ambiguous_next_to_another_column_of_the_name() {
    let setup = "create table people (id int8, name text, age int8);";
    let ambiguous = |column: &str, candidates: &[&str]| FindingKind::AmbiguousColumn {
        column: column.into(),
        candidates: candidates.iter().map(|name| (*name).to_owned()).collect(),
    };
    // Postgres: column reference "id" is ambiguous
    for sql in [
        "select id from users natural join people, posts",
        "select id from users join people using (id), posts",
        "select id from users join people using (id) join posts on true",
    ] {
        assert_eq!(
            findings_after(setup, sql),
            [ambiguous("id", &["users", "people", "posts"])],
            "{sql}"
        );
    }
    // A column only one side has, a merged column, and qualified columns are fine.
    assert_eq!(
        findings_after(
            setup,
            "select age, title, users.id, posts.id from users natural join people, posts"
        ),
        []
    );
    assert_eq!(
        findings_after(setup, "select id, nope from users natural join people"),
        [unknown_column(None, "nope")]
    );
}

#[test]
fn a_scalar_subquery_of_a_star_is_named_after_its_first_column() {
    // Postgres names `(select * from t)` after the column the `*` expands to.
    let setup = "create table one (a int);";
    assert_eq!(
        findings_after(setup, "select a, nope from (select (select * from one)) s"),
        [unknown_column(None, "nope")]
    );
    assert_eq!(
        findings_after(
            setup,
            "select a, nope from (select (select one.* from one where a = s.id) from users s) q"
        ),
        [unknown_column(None, "nope")]
    );
    assert_eq!(
        findings_after(
            setup,
            "select a, nope from (select (select (select * from one))) s"
        ),
        [unknown_column(None, "nope")]
    );
    // ORDER BY sees the name too.
    assert_eq!(
        findings_after(setup, "select (select * from one) order by a"),
        []
    );
    // CTEs in scope are expanded, not relations of the same name.
    assert_eq!(
        findings_after(
            setup,
            "with one as (select 1 as b) select b, nope from (select (select * from one)) s"
        ),
        [unknown_column(None, "nope")]
    );
}

#[test]
fn functional_field_notation() {
    // `a(p)` is field `a` of the composite column `p` (`ParseFuncOrColumn`).
    let setup = "create type pr as (a int, b text); create table tt (id int, p pr);";
    assert_eq!(findings_after(setup, "select a(p), b(tt.p) from tt"), []);
}

#[test]
fn wrappers() {
    assert_eq!(
        findings("create view v as select nope from users"),
        [unknown_column(None, "nope")]
    );
    assert_eq!(
        findings("create table t as select nope from users"),
        [unknown_column(None, "nope")]
    );
    assert_eq!(
        findings("explain select * from nope"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
    assert_valid("copy (select id from users) to stdout");
}

#[test]
fn objects_created_in_the_file() {
    let setup = "create temp table scratch (id int);
                 create table items (id int, label text);
                 alter table items add column price numeric;
                 create function add_one(value int) returns int language sql as 'select value + 1';
                 create type mood as enum ('ok');";
    assert_eq!(
        findings_after(
            setup,
            "select scratch.id, items.price, add_one(1), null::mood from scratch, items"
        ),
        []
    );
    assert_eq!(
        findings_after(setup, "select add_one(1, 2)"),
        [FindingKind::UnknownFunction {
            schema: None,
            name: "add_one".into(),
            arg_count: 2,
            name_exists: true
        }]
    );
}

#[test]
fn unknown_objects_are_silent() {
    let setup = "do $$ begin execute 'create table x ()'; end $$;";
    assert_eq!(findings_after(setup, "select a.b, c from x as a, nope"), []);
    assert_eq!(findings_after(setup, "select anything()"), []);
    // XMLTABLE items are not modelled.
    assert_valid(
        "select t.anything from xmltable('/a' passing '<a/>' columns x int path 'x') as t",
    );
}

#[test]
fn function_context_has_the_input_parameters() {
    let context = |sql: &str| {
        let Some(NodeEnum::CreateFunctionStmt(n)) = pgls_query::parse(sql).unwrap().into_root()
        else {
            panic!("not a CREATE FUNCTION: {sql}");
        };
        FunctionContext::from_create_function(&n).unwrap()
    };
    let param =
        |name: Option<&str>, type_schema: Option<&str>, type_name: &str, is_array| FunctionParam {
            name: name.map(Into::into),
            type_schema: type_schema.map(Into::into),
            type_name: type_name.into(),
            is_array,
        };

    let add = context(
        "create function public.add(a integer[], int) returns int language sql as 'select 1'",
    );
    assert_eq!(add.function_name, "add");
    assert_eq!(
        add.params,
        [
            param(Some("a"), Some("pg_catalog"), "int4", true),
            param(None, Some("pg_catalog"), "int4", false),
        ]
    );
    // `OUT` and `RETURNS TABLE` columns are not in scope, and don't count for `$n`.
    assert_eq!(
        context("create function f(p bigint) returns table(id bigint) language sql as 'select 1'")
            .params,
        [param(Some("p"), Some("pg_catalog"), "int8", false)]
    );
    assert_eq!(
        context(
            "create function f(out x int, a text, inout b int, variadic c int[]) language sql as 'select 1, 2'"
        )
        .params,
        [
            param(Some("a"), None, "text", false),
            param(Some("b"), Some("pg_catalog"), "int4", false),
            param(Some("c"), Some("pg_catalog"), "int4", true),
        ]
    );
}

#[test]
fn function_bodies() {
    let function = FunctionContext {
        function_name: "get_name".into(),
        params: vec![
            FunctionParam {
                name: Some("row_arg".into()),
                type_schema: Some("public".into()),
                type_name: "users".into(),
                is_array: false,
            },
            FunctionParam {
                name: Some("prefix".into()),
                type_schema: None,
                type_name: "text".into(),
                is_array: false,
            },
        ],
        plpgsql: None,
        volatility: None,
    };
    let findings = |sql: &str| -> Vec<FindingKind> {
        resolve_after("", sql, Some(&function))
            .findings
            .into_iter()
            .map(|finding| finding.kind)
            .collect()
    };

    // GitHub issue #705.
    assert_eq!(findings("select row_arg.name"), []);
    assert_eq!(
        findings("select row_arg, prefix, get_name.prefix, $1, $2"),
        []
    );
    assert_eq!(findings("select prefix || name from users"), []);
    assert_eq!(
        findings("select row_arg.nope"),
        [unknown_column(Some("row_arg"), "nope")]
    );
    assert!(!resolve_after("", "select row_arg.name", Some(&function)).database_only);
}

#[test]
fn database_only() {
    let database_only = |setup: &str, sql: &str| resolve_after(setup, sql, None).database_only;

    assert!(database_only("", "select * from users"));
    assert!(database_only("", "select 1"));
    assert!(database_only(
        "",
        "insert into users (id) select id from posts"
    ));
    assert!(database_only("", "create view v as select id from users"));
    assert!(database_only(
        "",
        "merge into users using posts on posts.user_id = users.id when matched then delete"
    ));
    assert!(database_only(
        "",
        "select count(*) from users join posts using (id)"
    ));

    assert!(!database_only(
        "create table t2 (id int)",
        "select * from t2"
    ));
    assert!(!database_only(
        "alter table users add column x int",
        "select * from users"
    ));
    assert!(!database_only(
        "create table t (id int)",
        "with t as (select id from t) select id from t"
    ));
    assert!(!database_only("", "select * from nope"));
    assert!(!database_only("", "select 'users'::regclass"));
    assert!(!database_only("", "explain select 1"));
    assert!(!database_only("", "select id into t3 from users"));
    assert!(!database_only("", "select xmlelement(name a)"));
    assert!(!database_only("", "create table t4 (id int)"));
    assert!(!database_only(
        "do $$ begin end $$",
        "select * from anything"
    ));
    // The database doesn't know the labels that the file adds to an enum or renames.
    assert!(database_only("", "select 'happy'::mood"));
    assert!(!database_only(
        "alter type mood add value 'sad'",
        "select 'sad'::mood"
    ));
    assert!(!database_only(
        "alter type mood rename value 'happy' to 'glad'",
        "select 'glad'::mood"
    ));
    assert!(!database_only(
        "alter type mood add value 'sad'",
        "merge into users u using posts p on u.id = p.user_id \
         when matched then update set name = 'sad'::mood::text"
    ));
}

#[test]
fn function_return_types() {
    let mismatch = |declared: &str, expected: usize, found: usize| {
        vec![FindingKind::FunctionReturnMismatch {
            declared: declared.into(),
            mismatch: ReturnMismatch::ColumnCount { expected, found },
        }]
    };
    let no_rows = |declared: &str| {
        vec![FindingKind::FunctionReturnMismatch {
            declared: declared.into(),
            mismatch: ReturnMismatch::NoRows,
        }]
    };

    // GitHub issue #431: a composite result needs one column per attribute, or the whole row.
    assert_eq!(
        findings(
            "create function f(user_id int8) returns users language sql as $$
                select u.id from users u where u.id = user_id; select u.id, u.name, 1 from users u
            $$"
        ),
        mismatch("users", 2, 3)
    );
    assert_eq!(
        findings("create function f() returns setof public.users language sql as 'select 1, 2, 3'"),
        mismatch("users", 2, 3)
    );
    assert_valid(
        "create function f(user_id int8) returns users language sql as $$ select * from users u where u.id = user_id $$",
    );
    assert_valid("create function f() returns users language sql as 'select u from users u'");
    assert_valid("create function f() returns setof address language sql as $$ select 'a', 'b' $$");

    // Scalars need exactly one column.
    assert_eq!(
        findings("create function f() returns int language sql as 'select 1, 2'"),
        mismatch("integer", 1, 2)
    );
    assert_eq!(
        findings("create function f() returns text[] language sql as 'select 1, 2'"),
        mismatch("text[]", 1, 2)
    );
    assert_valid("create function f(a int, b int) returns int language sql as 'select $1 + $2'");

    // Output parameters and `RETURNS TABLE`.
    assert_eq!(
        findings("create function f(a int, out x int, out y text) language sql as 'select a'"),
        []
    );
    assert_eq!(
        findings(
            "create function f(a int, out x int, out y text) language sql as 'select a, a, a'"
        ),
        mismatch("record", 2, 3)
    );
    assert_eq!(
        findings(
            "create function f() returns table (x int, y text, z text) language sql as 'select 1, 2'"
        ),
        mismatch("record", 3, 2)
    );
    assert_eq!(
        findings("create function f() returns table (x int) language sql as 'select 1, 2'"),
        mismatch("integer", 1, 2)
    );

    // `RETURNING`, and statements that return no rows.
    assert_eq!(
        findings(
            "create function f() returns users language sql as 'insert into users (id) values (1) returning id, name, id'"
        ),
        mismatch("users", 2, 3)
    );
    assert_valid(
        "create function f() returns users language sql as 'delete from users returning *'",
    );
    assert_eq!(
        findings("create function f() returns int language sql as 'delete from users'"),
        no_rows("integer")
    );
    assert_eq!(
        findings("create function f() returns record language sql as 'create table t ()'"),
        no_rows("record")
    );
    assert_valid("create function f() returns void language sql as 'delete from users'");

    // `BEGIN ATOMIC` and `RETURN` bodies.
    assert_eq!(
        findings(
            "create function f() returns int language sql begin atomic select 1; select 1, 2; end"
        ),
        mismatch("integer", 1, 2)
    );
    assert_valid(
        "create function f() returns users language sql return (select u from users u limit 1)",
    );

    // Unknown shapes are silent.
    assert_valid("create function f() returns record language sql as 'select 1, 2'");
    assert_valid("create function f(a anyelement) returns int language sql as 'select a, a'");
    assert_valid("create function f() returns anyelement language sql as 'select 1, 2'");
    assert_valid("create function f() returns users.id%type language sql as 'select 1, 2'");
    assert_valid("create function f() returns int language sql as 'select * from nope'");
    assert_valid("create function f() returns int language sql as 'select nope.*, 1 from nope'");
    assert_valid("create function f() returns int language sql as 'not sql at all'");
    assert_valid("create function f() returns int language plpgsql as 'select 1, 2'");
    assert_valid("create procedure p() language sql as 'select 1, 2'");
    // Enums are scalars.
    assert_eq!(
        findings_after(
            "create type mood as enum ('ok'); create domain name_text as text;",
            "create function f() returns mood language sql as 'select 1, 2'"
        ),
        mismatch("mood", 1, 2)
    );
    // A composite type created in the file.
    assert_eq!(
        findings_after(
            "create type pair as (a int, b int);",
            "create function f() returns pair language sql as 'select 1, 2, 3'"
        ),
        mismatch("pair", 2, 3)
    );
}

/// Typing a sublink resolved its subquery again, at every level of nesting, which took time
/// exponential in the depth.
#[test]
fn nested_subqueries_are_resolved_a_bounded_number_of_times() {
    for (open, close) in [
        ("(select ", ")"),
        ("(select 1 where ", ") = 1"),
        ("(select 1 union select ", ")"),
    ] {
        let sql = |depth: usize| format!("select {}1{};", open.repeat(depth), close.repeat(depth));
        // As deep as prost decodes.
        let depth = (1..)
            .take_while(|&depth| pgls_query::parse(&sql(depth)).is_ok())
            .last()
            .unwrap();
        nodes::RESOLVED_QUERIES.with(|count| count.set(0));
        assert_valid(&sql(depth));
        let resolved = nodes::RESOLVED_QUERIES.with(std::cell::Cell::get);
        assert!(
            resolved <= 4 * (depth + 1),
            "{open}: {resolved} for {depth} levels"
        );
    }
}

/// A subquery sees the columns of the enclosing query, so a correlated scalar subquery has their
/// type, like in Postgres.
#[test]
fn correlated_scalar_subquery_has_the_type_of_the_outer_column() {
    let search_path = search_path();
    let catalog = Catalog::from_base(database());
    let stmt = pgls_query::parse("select (select u.id) as id from users u")
        .unwrap()
        .into_root()
        .unwrap();
    let node = pgls_query::protobuf::Node { node: Some(stmt) };
    let columns = query_columns(&node, &catalog, &search_path, None).unwrap();
    assert_eq!(columns.len(), 1);
    assert_eq!(columns[0].name, "id");
    // `users.id` is int8, oid 20.
    assert_eq!(
        columns[0].ty,
        Some(pgls_catalog::typing::Type::Named(
            pgls_catalog::typing::TypeId::Snapshot(20)
        ))
    );
}

/// The names of the output columns of `sql`, if their types are known.
fn typed_output_names(sql: &str) -> Option<Vec<String>> {
    let catalog = Catalog::from_base(database());
    let parsed = pgls_query::parse(sql).expect("valid sql");
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    query_columns(&query, &catalog, &search_path(), None)
        .map(|columns| columns.into_iter().map(|column| column.name).collect())
}

#[test]
fn alias_column_names_apply_to_typed_columns() {
    assert_eq!(
        typed_output_names("select * from users as u(a)"),
        Some(vec!["a".into(), "name".into()])
    );
    assert_eq!(
        typed_output_names("select * from (select 1 as x, 2 as y) as s(a)"),
        Some(vec!["a".into(), "y".into()])
    );
    assert_eq!(
        typed_output_names("select * from (users join posts on true) as j(a)")
            .and_then(|names| names.first().cloned()),
        Some("a".into())
    );
    // Postgres rejects more names than columns, so the columns are unknown, like the untyped
    // ones.
    assert_eq!(
        typed_output_names("select * from users as u(a, b, c)"),
        None
    );
    assert_eq!(
        typed_output_names("select * from (select 1 as x) as s(a, b)"),
        None
    );
}

#[test]
fn cte_column_lists_apply_to_typed_columns() {
    assert_eq!(
        typed_output_names("with c(x) as (select 1 as a, 2 as b) select * from c"),
        Some(vec!["x".into(), "b".into()])
    );
    let catalog = Catalog::from_base(database());
    let parsed =
        pgls_query::parse("with c(x) as (select 1::int8 as a) select x from c").expect("valid sql");
    let query = pgls_query::protobuf::Node {
        node: parsed.stmts().first().map(|node| (**node).clone()),
    };
    let columns = query_columns(&query, &catalog, &search_path(), None).expect("known columns");
    assert_eq!(
        columns[0].ty,
        catalog
            .builtin_type("int8")
            .map(pgls_catalog::typing::Type::Named)
    );
    // Postgres rejects more names than columns, so the columns are unknown.
    assert_eq!(
        typed_output_names("with c(x, y) as (select 1 as a) select * from c"),
        None
    );
}

#[test]
fn stars_expand_like_expand_column_ref_star() {
    // `t.*` finds its item in an outer level too, like `t.c`.
    assert_eq!(
        findings("select s.id, s.nope from users u, lateral (select u.*) s"),
        [unknown_column(Some("s"), "nope")]
    );
    // `s.t.*` is an unaliased relation of the schema.
    assert_eq!(
        findings("select s.id, s.nope from (select public.users.* from public.users) s"),
        [unknown_column(Some("s"), "nope")]
    );
    // An item whose name we don't know may be the one the qualifier names.
    assert_eq!(
        findings(
            "select s.nope from users u, lateral (select u.* from xmltable('/a' passing '<a/>' columns x int)) s"
        ),
        []
    );
}

#[test]
fn field_stars_expand_to_the_fields_of_a_composite() {
    let setup = "create table places (addr address, n int);";
    assert_eq!(
        findings_after(
            setup,
            "select s.street, s.city, s.nope from (select (p.addr).* from places p) s"
        ),
        [unknown_column(Some("s"), "nope")]
    );
    assert_eq!(
        findings_after(
            setup,
            "select s.addr, s.nope from (select (places).* from places) s"
        ),
        [unknown_column(Some("s"), "nope")]
    );
    // Fields of a value that isn't composite, or whose type is unknown, are unknown.
    assert_eq!(
        findings_after(setup, "select s.nope from (select (n).* from places) s"),
        []
    );
    assert_eq!(
        findings_after(setup, "select s.nope from (select (x).* from nope) s"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
}

#[test]
fn inserts_count_the_columns_of_stars() {
    assert_eq!(
        findings("insert into users (id) select * from users"),
        [FindingKind::InsertColumnMismatch {
            expected: 1,
            found: 2
        }]
    );
    assert_eq!(
        findings("insert into users select p.*, 1 from posts p"),
        [FindingKind::InsertColumnMismatch {
            expected: 2,
            found: 4
        }]
    );
    assert_eq!(
        findings("insert into users select 1 union select * from posts"),
        []
    );
    // The width of `*` over something unknown is unknown.
    assert_eq!(
        findings("insert into users (id) select * from nope"),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "nope".into()
        }]
    );
    assert_valid("insert into users (id, name) select * from users");
}

/// Moved from the catalog's `sequence_columns_have_types`: queries see the typed columns of
/// sequences, from the database and from the file.
#[test]
fn sequence_columns_have_types_in_queries() {
    use pgls_catalog::typing::{Type, TypeId};

    let builtin = |id: i64, name: &str| pgls_catalog::PostgresType {
        id,
        schema: "pg_catalog".into(),
        name: name.into(),
        typtype: "b".into(),
        ..Default::default()
    };
    let snapshot = Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        types: vec![builtin(16, "bool"), builtin(20, "int8")],
        sequences: vec![pgls_catalog::Sequence {
            id: 3,
            schema: "public".into(),
            name: "database_seq".into(),
        }],
        typing_metadata: true,
        ..Default::default()
    };
    let search_path = search_path();
    let mut catalog = Catalog::from_snapshot(snapshot);
    for stmt in pgls_query::parse("create sequence file_seq;")
        .expect("valid sql")
        .stmts()
    {
        catalog.apply(stmt, &search_path, None);
    }
    let int8 = Some(Type::Named(TypeId::Snapshot(20)));
    for sequence in ["database_seq", "file_seq"] {
        let query = pgls_query::parse(&format!("select last_value from {sequence}"))
            .expect("valid sql")
            .stmts()
            .first()
            .map(|node| (**node).clone());
        let output = query_columns(
            &pgls_query::protobuf::Node { node: query },
            &catalog,
            &search_path,
            None,
        )
        .unwrap_or_else(|| panic!("output of {sequence}"));
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].ty, int8, "{sequence}");
    }
}

/// Moved from the catalog's tests: the catalog derives the columns of views, `CREATE TABLE AS`
/// and `SELECT INTO` from the output of their query.
#[test]
fn derived_columns_of_views_and_table_as() {
    use pgls_catalog::RelationKind;

    let search_path = search_path();
    let mut catalog = Catalog::from_base(database());
    let setup = "create view v1 as select * from users;
         create view v2 (ident) as select u.id, upper(name), 1, name::text as n2, case when true then 1 end, now()::date from users u;
         create table t3 as select users.* from users;
         create materialized view m4 as select id from users union select 2;
         select id, name into t5 from users;
         create view v6 as select * from users join users u2 using (id);
         create view v7 as values (1, 2);
         create view v8 as select exists (select 1), array[1], coalesce(1, 2), greatest(1), current_date;";
    for stmt in pgls_query::parse(setup).expect("valid sql").stmts() {
        apply_resolved(&mut catalog, stmt, &search_path);
    }
    let column_names =
        |catalog: &Catalog, schema: Option<&str>, name: &str, search_path: &[String]| {
            catalog
                .relation(schema, name, search_path)
                .found()
                .and_then(|relation| relation.columns)
                .map(|columns| columns.into_iter().map(|c| c.name).collect::<Vec<_>>())
        };
    assert_eq!(
        column_names(&catalog, None, "v1", &search_path).unwrap(),
        ["id", "name"]
    );
    assert_eq!(
        column_names(&catalog, None, "v2", &search_path).unwrap(),
        ["ident", "upper", "?column?", "n2", "case", "now"]
    );
    assert_eq!(
        column_names(&catalog, None, "t3", &search_path).unwrap(),
        ["id", "name"]
    );
    let m4 = catalog.relation(None, "m4", &search_path).found().unwrap();
    assert_eq!(m4.kind, RelationKind::MaterializedView);
    assert_eq!(m4.columns.unwrap()[0].name, "id");
    assert_eq!(
        column_names(&catalog, None, "t5", &search_path).unwrap(),
        ["id", "name"]
    );
    // `USING (id)` merges `id`, but `name` appears twice, which Postgres rejects.
    assert!(
        catalog
            .relation(None, "v6", &search_path)
            .found()
            .unwrap()
            .columns
            .is_none()
    );
    assert_eq!(
        column_names(&catalog, None, "v7", &search_path).unwrap(),
        ["column1", "column2"]
    );
    assert_eq!(
        column_names(&catalog, None, "v8", &search_path).unwrap(),
        ["exists", "array", "coalesce", "greatest", "current_date"]
    );
}
