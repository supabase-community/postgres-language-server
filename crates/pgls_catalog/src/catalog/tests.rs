use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::Snapshot;

use super::{Catalog, CatalogBase};
use crate::Behavior;
use crate::lookup::{ClassKind, FunctionKind, Lookup, Origin, RelationKind};

fn schema(name: &str) -> crate::Schema {
    crate::Schema {
        name: name.into(),
        ..Default::default()
    }
}

/// A database with the schemas `public` and `app`, the table `public.users (id, name)` with the
/// index `users_name_idx`, and the function `public.greet(text, text default)`.
fn base() -> Arc<CatalogBase> {
    let schemas = vec![schema("public"), schema("app"), schema("pg_catalog")];
    let tables = vec![crate::Table {
        id: 1,
        schema: "public".into(),
        name: "users".into(),
        ..Default::default()
    }];
    let columns = ["id", "name"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| crate::Column {
            name: name.into(),
            table_name: "users".into(),
            table_oid: 1,
            class_kind: crate::ColumnClassKind::OrdinaryTable,
            number: i as i64 + 1,
            schema_name: "public".into(),
            type_id: 25,
            type_name: Some("text".into()),
            is_nullable: true,
            is_primary_key: false,
            is_unique: false,
            default_expr: None,
            generated: crate::Generated::No,
            identity: crate::Identity::No,
            varchar_length: None,
            comment: None,
        })
        .collect();
    let functions = vec![crate::Function {
        schema: "public".into(),
        name: "greet".into(),
        args: crate::FunctionArgs {
            args: vec![
                crate::FunctionArg {
                    mode: "in".into(),
                    name: "first".into(),
                    type_id: 25,
                    has_default: Some(false),
                },
                crate::FunctionArg {
                    mode: "in".into(),
                    name: "last".into(),
                    type_id: 25,
                    has_default: Some(true),
                },
            ],
        },
        ..Default::default()
    }];
    let indexes = vec![crate::Index {
        id: 2,
        schema: "public".into(),
        name: "users_name_idx".into(),
        table_name: "users".into(),
        columns: Some(vec!["name".into()]),
    }];
    let cache = Snapshot {
        schemas,
        tables,
        columns,
        functions,
        indexes,
        typing_metadata: true,
        ..Default::default()
    };
    Arc::new(CatalogBase::new(Arc::new(cache)))
}

fn path(schemas: &[&str]) -> Vec<String> {
    schemas.iter().map(|s| s.to_string()).collect()
}

fn catalog_after(sql: &str, search_path: &[String]) -> Catalog {
    catalog_of(base(), sql, search_path)
}

fn catalog_of(base: Arc<CatalogBase>, sql: &str, search_path: &[String]) -> Catalog {
    let mut catalog = Catalog::from_base(base);
    let parsed = pgls_query::parse(sql).expect("valid sql");
    for stmt in parsed.stmts() {
        catalog.apply(stmt, search_path, None);
    }
    catalog
}

fn column_names(
    catalog: &Catalog,
    schema: Option<&str>,
    name: &str,
    search_path: &[String],
) -> Option<Vec<String>> {
    catalog
        .relation(schema, name, search_path)
        .found()
        .and_then(|relation| relation.columns)
        .map(|columns| columns.into_iter().map(|c| c.name).collect())
}

#[test]
fn database_objects_are_found() {
    let search_path = path(&["public"]);
    let catalog = Catalog::from_base(base());

    let users = catalog
        .relation(None, "users", &search_path)
        .found()
        .unwrap();
    assert_eq!(users.origin, Origin::Database);
    assert_eq!(
        column_names(&catalog, None, "users", &search_path).unwrap(),
        ["id", "name"]
    );
    assert_eq!(
        catalog.relation(None, "nope", &search_path),
        Lookup::Missing
    );
    assert_eq!(
        catalog.relation(Some("app"), "users", &search_path),
        Lookup::Missing
    );

    let Lookup::Found(greet) = catalog.functions(None, "greet", &search_path) else {
        panic!("greet is missing");
    };
    assert_eq!((greet[0].min_args, greet[0].max_args), (1, Some(2)));
    assert_eq!(catalog.schema("app"), Lookup::Found(()));
    assert_eq!(catalog.schema("nope"), Lookup::Missing);
}

/// The snapshot doesn't list a schema that the user has no privileges on, but the types in it.
#[test]
fn schemas_without_privileges_are_unknown() {
    let mut snapshot = Snapshot::clone(base().snapshot());
    snapshot.types.push(crate::PostgresType {
        id: 9000,
        schema: "hidden".into(),
        name: "secret".into(),
        ..Default::default()
    });
    let base = Arc::new(CatalogBase::new(Arc::new(snapshot)));
    let search_path = path(&["hidden", "app"]);
    let after = |sql: &str| {
        let mut catalog = Catalog::from_base(Arc::clone(&base));
        for stmt in pgls_query::parse(sql).expect("valid sql").stmts() {
            catalog.apply(stmt, &search_path, None);
        }
        catalog
    };

    let catalog = after("create table created (id int)");
    assert_eq!(catalog.schema("hidden"), Lookup::Unknown);
    assert_eq!(catalog.schema("nope"), Lookup::Missing);
    // Postgres skips the schema in the search path.
    let created = catalog.relation(None, "created", &search_path).found();
    assert_eq!(created.map(|relation| relation.schema), Some("app".into()));

    assert_eq!(
        after("drop schema hidden").schema("hidden"),
        Lookup::Missing
    );
    let renamed = after("alter schema hidden rename to shown");
    assert_eq!(renamed.schema("shown"), Lookup::Unknown);
    let created = after("create schema if not exists hidden; create table created (id int)");
    assert_eq!(created.schema("hidden"), Lookup::Found(()));
}

#[test]
fn without_database_everything_is_unknown() {
    let catalog = Catalog::without_database();
    assert_eq!(
        catalog.relation(Some("public"), "users", &[]),
        Lookup::Unknown
    );
    assert_eq!(catalog.functions(None, "greet", &[]), Lookup::Unknown);
    assert_eq!(catalog.schema("public"), Lookup::Unknown);
}

#[test]
fn relation_at_creation_is_where_create_table_puts_it() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table app.created (a int); create temp table scratch (a int);",
        &search_path,
    );
    let state = |sql: &str| {
        let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let pgls_query::NodeEnum::CreateTableAsStmt(stmt) = stmt else {
            panic!("not a CREATE TABLE AS: {sql}");
        };
        let relation = stmt.into.unwrap().rel.unwrap();
        match catalog.relation_at_creation(&relation, &search_path) {
            Lookup::Found(_) => "found",
            Lookup::Missing => "missing",
            Lookup::Unknown => "unknown",
        }
    };
    assert_eq!(state("create table users as select 1"), "found");
    assert_eq!(state("create table app.created as select 1"), "found");
    assert_eq!(state("create table created as select 1"), "missing");
    assert_eq!(state("create table nope as select 1"), "missing");
    // A temporary table is created in `pg_temp`, also when one of the search path has its name.
    assert_eq!(state("create temp table scratch as select 1"), "found");
    assert_eq!(state("create temp table users as select 1"), "missing");
    assert_eq!(
        state("create table pg_catalog.pg_class as select 1"),
        "unknown"
    );
}

#[test]
fn select_into_of_a_set_operation_creates_the_table() {
    let search_path = path(&["public"]);
    let mut catalog = Catalog::new(Some(base()));
    // Postgres takes the `INTO` from the left-most select of the set operation.
    let stmt = pgls_query::parse("select 1 as a into t union select 2")
        .unwrap()
        .into_root()
        .unwrap();
    let output = [crate::TypedColumn {
        name: "a".into(),
        ty: None,
    }];
    catalog.apply(&stmt, &search_path, Some(&output));
    assert_eq!(
        column_names(&catalog, None, "t", &search_path).unwrap(),
        ["a"]
    );
}

#[test]
fn temporary_tables_live_in_pg_temp() {
    let search_path = path(&["public"]);
    let catalog = catalog_after("create temp table scratch (id int);", &search_path);
    let scratch = catalog
        .relation(None, "scratch", &search_path)
        .found()
        .unwrap();
    assert_eq!(scratch.schema, "pg_temp");
    assert_eq!(scratch.origin, Origin::File);
    assert!(
        catalog
            .relation(Some("pg_temp"), "scratch", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(
        catalog.relation(Some("public"), "scratch", &search_path),
        Lookup::Missing
    );
}

#[test]
fn unqualified_objects_are_created_in_the_first_existing_schema() {
    let search_path = path(&["$user", "missing", "app", "public"]);
    let catalog = catalog_after("create table item (id int);", &search_path);
    assert!(
        catalog
            .relation(Some("app"), "item", &search_path)
            .found()
            .is_some()
    );
}

#[test]
fn dml_between_ddl_changes_nothing() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "insert into users values (1, 'a'); update users set name = 'b'; delete from users; select 1; set lock_timeout = '1s';",
        &search_path,
    );
    assert!(!catalog.is_tainted());
    assert_eq!(
        catalog.relation(None, "nope", &search_path),
        Lookup::Missing
    );
}

#[test]
fn table_columns_follow_like_inherits_and_alter_table() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table base_t (a int, b int);
         create table child (c int) inherits (base_t);
         create table copy (like users, extra int);
         alter table base_t add column d int, drop column b;
         alter table child rename column c to e;
         alter table users alter column name type varchar(10);",
        &search_path,
    );
    assert_eq!(
        column_names(&catalog, None, "base_t", &search_path).unwrap(),
        ["a", "d"]
    );
    assert_eq!(
        column_names(&catalog, None, "child", &search_path).unwrap(),
        ["a", "e", "d"]
    );
    assert_eq!(
        column_names(&catalog, None, "copy", &search_path).unwrap(),
        ["id", "name", "extra"]
    );
    let users = catalog
        .relation(None, "users", &search_path)
        .found()
        .unwrap();
    assert_eq!(users.origin, Origin::File);
    assert_eq!(
        users.columns.unwrap()[1].type_name.as_deref(),
        Some("varchar")
    );
}

#[test]
fn partitions_and_typed_tables_inherit_columns() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table events (id int, at timestamptz) partition by range (at);
         create table events_2024 partition of events for values from ('2024-01-01') to ('2025-01-01');
         create type pair as (l int, r int);
         create table pairs of pair;",
        &search_path,
    );
    let events = catalog
        .relation(None, "events", &search_path)
        .found()
        .unwrap();
    assert_eq!(events.kind, RelationKind::PartitionedTable);
    assert_eq!(
        column_names(&catalog, None, "events_2024", &search_path).unwrap(),
        ["id", "at"]
    );
    assert_eq!(
        column_names(&catalog, None, "pairs", &search_path).unwrap(),
        ["l", "r"]
    );
}

#[test]
fn partitions_inherit_identity_since_postgres_17() {
    let sql = "create table events (id int generated always as identity, at date) partition by range (at);
         create table events_2025 partition of events for values from ('2025-01-01') to ('2026-01-01');
         alter table events add column seq int generated always as identity;
         create table base_t (id int generated always as identity);
         create table copies (n int) inherits (base_t);";
    let tables = ["events", "events_2025", "copies"];
    use crate::Identity::{Always, No};
    assert_eq!(
        identities_after(sql, Some(180_000), &tables),
        [
            vec![Always, No, Always],
            vec![Always, No, Always],
            vec![No, No],
        ]
    );
    assert_eq!(
        identities_after(sql, Some(160_000), &tables),
        [vec![Always, No, Always], vec![No, No, No], vec![No, No],]
    );
    assert_eq!(identities_after(sql, None, &tables)[1], [No, No, No]);
}

#[test]
fn identity_follows_attach_and_detach_since_postgres_17() {
    use crate::Identity::{Always, No};
    let sql = "create table events (id int generated always as identity, at date) partition by range (at);
         create table events_2025 partition of events for values from ('2025-01-01') to ('2026-01-01') partition by range (at);
         create table events_2025_h1 partition of events_2025 for values from ('2025-01-01') to ('2025-07-01');
         alter table events detach partition events_2025;
         create table attached (id int not null, at date);
         alter table events attach partition attached for values from ('2026-01-01') to ('2027-01-01');";
    let tables = ["events_2025", "events_2025_h1", "attached"];
    assert_eq!(
        identities_after(sql, Some(180_000), &tables),
        [vec![No, No], vec![No, No], vec![Always, No]]
    );
    assert_eq!(
        identities_after(sql, None, &tables),
        [vec![No, No], vec![No, No], vec![No, No]]
    );
}

#[test]
fn identity_changes_dont_recurse_to_inheritance_children() {
    use crate::Identity::{Always, ByDefault, No};
    // Before Postgres 17, identity changes recurse to no child, and partitions keep their own
    // identity through `ATTACH` and `DETACH`.
    let sql = "create table events (id int not null, at date) partition by range (at);
         create table events_2025 partition of events for values from ('2025-01-01') to ('2026-01-01');
         alter table events_2025 alter column id add generated always as identity;
         create table events_2026 partition of events for values from ('2026-01-01') to ('2027-01-01');
         alter table events_2026 alter column id add generated always as identity;
         alter table events alter column id add generated by default as identity;
         alter table events detach partition events_2026;
         create table attached (id int generated always as identity, at date);
         alter table events attach partition attached for values from ('2027-01-01') to ('2028-01-01');
         create table base_t (id int generated always as identity);
         create table own_child () inherits (base_t);
         alter table own_child alter column id add generated always as identity;
         alter table base_t alter column id set generated by default;";
    let tables = [
        "events",
        "events_2025",
        "events_2026",
        "attached",
        "own_child",
    ];
    assert_eq!(
        identities_after(sql, Some(160_000), &tables),
        [
            vec![ByDefault, No],
            vec![Always, No],
            vec![Always, No],
            vec![Always, No],
            vec![Always],
        ]
    );
    assert_eq!(
        identities_after(sql, None, &tables),
        [
            vec![ByDefault, No],
            vec![No, No],
            vec![No, No],
            vec![No, No],
            vec![Always],
        ]
    );
}

/// The identity of the columns of `tables` after `sql`, with the server version `version_num`.
fn identities_after<const N: usize>(
    sql: &str,
    version_num: Option<i64>,
    tables: &[&str; N],
) -> [Vec<crate::Identity>; N] {
    let search_path = path(&["public"]);
    let snapshot = Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        version: crate::Version {
            version_num,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut catalog = Catalog::from_snapshot(snapshot);
    for stmt in pgls_query::parse(sql).expect("valid sql").stmts() {
        catalog.apply(stmt, &search_path, None);
    }
    tables.map(|table| {
        catalog
            .relation(None, table, &search_path)
            .found()
            .unwrap()
            .columns
            .unwrap()
            .into_iter()
            .map(|column| column.identity)
            .collect()
    })
}

#[test]
fn renames_and_schema_moves() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "alter table users rename to people;
         create type mood as enum ('ok');
         alter type mood rename to feeling;
         alter type feeling set schema app;
         create function f() returns int language sql as 'select 1';
         alter function f() rename to g;
         alter function g set schema app;
         create table moved (id int);
         alter table moved set schema app;",
        &search_path,
    );
    assert_eq!(
        catalog.relation(None, "users", &search_path),
        Lookup::Missing
    );
    assert!(
        catalog
            .relation(None, "people", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(catalog.type_(None, "mood", &search_path), Lookup::Missing);
    assert_eq!(
        catalog.type_(None, "feeling", &search_path),
        Lookup::Missing
    );
    assert!(
        catalog
            .type_(Some("app"), "feeling", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(catalog.functions(None, "f", &search_path), Lookup::Missing);
    assert_eq!(catalog.functions(None, "g", &search_path), Lookup::Missing);
    assert!(matches!(
        catalog.functions(Some("app"), "g", &search_path),
        Lookup::Found(_)
    ));
    assert_eq!(
        catalog.relation(None, "moved", &search_path),
        Lookup::Missing
    );
    assert!(
        catalog
            .relation(Some("app"), "moved", &search_path)
            .found()
            .is_some()
    );
}

/// `CREATE TYPE name (...)` creates a base type, which fills in the shell that its functions name.
#[test]
fn base_types_fill_in_their_shell() {
    let search_path = path(&["public"]);
    let sql = "create type point3;
        create function point3_in(cstring) returns point3 language internal as 'int4in';
        create type point3 (input = point3_in, output = point3_out, category = 'N');
        create type point4 (input = point4_in, output = point4_out);";
    let catalog = catalog_after(sql, &search_path);
    let type_of = |name| catalog.type_(None, name, &search_path).found().unwrap();
    let point3 = type_of("point3");
    assert_eq!(point3.kind, Some(crate::TypeKind::Base));
    assert_eq!(
        (point3.category, type_of("point4").category),
        (Some('N'), Some('U'))
    );
    assert_eq!(type_of("_point3").element, point3.id);

    let functions = catalog
        .functions(None, "point3_in", &search_path)
        .found()
        .unwrap();
    let signature = functions[0].signature.as_ref().unwrap();
    assert_eq!(signature.return_type, point3.id);

    let shell = catalog_after("create type point3;", &search_path);
    let shell = shell.type_(None, "point3", &search_path).found().unwrap();
    assert_eq!(shell.kind, Some(crate::TypeKind::Pseudo));
}

/// The array types of the file and of the database follow their types.
#[cfg(feature = "db")]
#[pgls_test_utils::db_test]
async fn array_types_follow_their_types(test_db: sqlx::PgPool) {
    use sqlx::Executor;
    test_db
        .execute(
            "create schema app; create type status as enum ('on'); create type app.color as enum ('r');
             create type pair as (a int); create table t (a int);",
        )
        .await
        .unwrap();
    let base = Arc::new(CatalogBase::new(Arc::new(
        Snapshot::load(&test_db).await.unwrap(),
    )));
    let search_path = path(&["public"]);
    // The statements, an array type that exists after them and one that doesn't.
    for (sql, found, missing) in [
        (
            "create type mood as enum ('ok'); alter type mood rename to feeling",
            "_feeling",
            "_mood",
        ),
        ("alter type status rename to state", "_state", "_status"),
        ("alter type app.color set schema public", "_color", ""),
        ("alter table t rename to u", "_u", "_t"),
        ("drop table t; create type pairs as (a int)", "_pairs", "_t"),
        ("drop type pair", "_t", "_pair"),
        ("create table made (a int); drop table made", "_t", "_made"),
    ] {
        let catalog = catalog_of(Arc::clone(&base), sql, &search_path);
        let array = catalog.type_(None, found, &search_path).found();
        let element = array
            .unwrap_or_else(|| panic!("{found}: {sql}"))
            .element
            .clone();
        let element_type = catalog
            .type_(None, &found[1..], &search_path)
            .found()
            .unwrap();
        assert!(element.is_some() && element == element_type.id, "{sql}");
        if !missing.is_empty() {
            assert!(
                catalog.type_(None, missing, &search_path).is_missing(),
                "{sql}"
            );
        }
    }
    // An unrelated type keeps the name.
    let sql = "create type _state as enum ('a'); alter type status rename to state";
    let catalog = catalog_of(Arc::clone(&base), sql, &search_path);
    let unrelated = catalog.type_(None, "_state", &search_path).found().unwrap();
    assert_eq!(unrelated.kind, Some(crate::TypeKind::Enum));
    let catalog = catalog_of(base, "alter type app.color set schema public", &search_path);
    assert!(catalog.type_(Some("app"), "_color", &[]).is_missing());
}

/// Dropping a relation drops its partitions, and with `CASCADE` its inheritance children and the
/// views that use it.
#[test]
fn dropped_relations_take_their_dependents_with_them() {
    let search_path = path(&["public"]);
    let state = |sql: &str, name: &str| {
        let catalog = catalog_after(sql, &search_path);
        match catalog.relation(None, name, &search_path) {
            Lookup::Found(_) => "found",
            Lookup::Missing => "missing",
            Lookup::Unknown => "unknown",
        }
    };
    let partitions = "create table p (a int) partition by list (a);
        create table p1 partition of p for values in (1) partition by list (a);
        create table p11 partition of p1 for values in (1);";
    for name in ["p", "p1", "p11"] {
        assert_eq!(
            state(&format!("{partitions} drop table p"), name),
            "missing"
        );
    }
    assert_eq!(state(&format!("{partitions} drop table p1"), "p"), "found");

    let views = "create table t (a int); create table child () inherits (t);
        create view v as select a from t; create materialized view mv as select a from v;
        create view other as select 1 as a; create view named as with t as (select 1) select * from t;";
    let after = |drop: &str, name: &str| state(&format!("{views} {drop}"), name);
    assert_eq!(after("drop table t cascade", "child"), "missing");
    assert_eq!(after("drop table t cascade", "v"), "unknown");
    assert_eq!(after("drop table t cascade", "mv"), "unknown");
    assert_eq!(after("drop table t cascade", "other"), "found");
    // The view names a `WITH` query, but the walk doesn't tell.
    assert_eq!(after("drop table t cascade", "named"), "unknown");
    assert_eq!(
        after("alter table t rename to u; drop table u cascade", "v"),
        "unknown"
    );
    assert_eq!(
        after("alter view v rename to w; drop table t cascade", "w"),
        "unknown"
    );
    assert_eq!(after("begin; drop table t cascade; rollback", "v"), "found");
    // Without `CASCADE`, Postgres rejects it if anything depends on it.
    assert_eq!(after("drop table t", "v"), "found");
    // A new table doesn't have the dependents of the old one.
    let recreated = "drop table t; create table t (a int); drop table t cascade";
    assert_eq!(after(recreated, "v"), "found");
}

/// Which partitions and views of the database depend on a dropped relation isn't known.
#[cfg(feature = "db")]
#[pgls_test_utils::db_test]
async fn database_dependents_of_dropped_relations_are_unknown(test_db: sqlx::PgPool) {
    use sqlx::Executor;
    test_db
        .execute(
            "create table p (a int) partition by list (a);
             create table p1 partition of p for values in (1); create index p1_a on p1 (a);
             create table t (a int); create view v as select a from t;",
        )
        .await
        .unwrap();
    let base = Arc::new(CatalogBase::new(Arc::new(
        Snapshot::load(&test_db).await.unwrap(),
    )));
    let search_path = path(&["public"]);
    let after = |sql: &str| catalog_of(Arc::clone(&base), sql, &search_path);
    let unknown = |catalog: &Catalog, name| {
        let relation = catalog.relation(None, name, &search_path).found();
        relation.unwrap().columns.is_none()
    };
    let catalog = after("drop table p");
    assert!(unknown(&catalog, "p1") && !unknown(&catalog, "v"));
    assert_eq!(catalog.index(None, "p1_a", &search_path), Lookup::Unknown);
    // Editor features still show what the database has.
    assert!(!unknown(&catalog.best_effort(), "p1"));

    assert!(!unknown(&after("drop table t"), "v"));
    assert!(unknown(&after("drop table t cascade"), "v"));
    assert!(!unknown(
        &after("begin; drop table t cascade; rollback"),
        "v"
    ));
    // One that only the file has takes nothing of the database with it.
    let catalog = after("create table made (a int); drop table made cascade");
    assert!(!unknown(&catalog, "v") && !unknown(&catalog, "p1"));
}

/// `CASCADE` changes the typed tables of a composite type, and their partitions, with it.
#[test]
fn typed_tables_follow_their_type() {
    let search_path = path(&["public"]);
    let columns = |sql: &str, table: &str| {
        let sql = format!("create type rt as (a int); create table x of rt; {sql}");
        let catalog = catalog_after(&sql, &search_path);
        column_names(&catalog, None, table, &search_path).map(|names| names.join(" "))
    };
    let add = "alter type rt add attribute b int cascade";
    assert_eq!(columns(add, "x").unwrap(), "a b");
    assert_eq!(
        columns("alter type rt add attribute b int", "x").unwrap(),
        "a"
    );
    let rename = "alter type rt rename attribute a to z cascade";
    assert_eq!(columns(rename, "x").unwrap(), "z");
    let drop = "alter type rt add attribute b int cascade; alter type rt drop attribute a cascade";
    assert_eq!(columns(drop, "x").unwrap(), "b");
    let partition = "create table p of rt partition by list (a);
        create table p1 partition of p for values in (1);";
    assert_eq!(columns(&format!("{partition} {add}"), "p1").unwrap(), "a b");
    // The type and the table keep their relation when they are renamed.
    let renamed = "alter type rt rename to rt2; alter table x rename to y;
        alter type rt2 add attribute b int cascade";
    assert_eq!(columns(renamed, "y").unwrap(), "a b");
    // `NOT OF` and `OF` change it.
    assert_eq!(
        columns(&format!("alter table x not of; {add}"), "x").unwrap(),
        "a"
    );
    let made = "create table y (a int); alter table y of rt;";
    assert_eq!(columns(&format!("{made} {add}"), "y").unwrap(), "a b");
    let recreated = "drop table x; create table x (a int);";
    assert_eq!(columns(&format!("{recreated} {add}"), "x").unwrap(), "a");
}

/// `DROP COLUMN ... CASCADE` drops the generated columns that use the column, which we don't know.
#[test]
fn dropping_a_column_with_cascade_makes_generated_columns_unknown() {
    let search_path = path(&["public"]);
    let columns = |sql: &str| {
        let table = "create table g (a int, b int, c int generated always as (b * 2) stored);";
        let catalog = catalog_after(&format!("{table} {sql}"), &search_path);
        column_names(&catalog, None, "g", &search_path)
    };
    assert_eq!(columns("alter table g drop column b cascade"), None);
    assert_eq!(columns("alter table g drop column b").unwrap(), ["a", "c"]);
    // Nothing depends on a generated column, and there is no column to drop.
    assert_eq!(
        columns("alter table g drop column c cascade").unwrap(),
        ["a", "b"]
    );
    let missing = "alter table g drop column if exists nope cascade";
    assert_eq!(columns(missing).unwrap(), ["a", "b", "c"]);
}

/// The snapshot has nothing of a database object that the file replaced, and the attributes that
/// the file gave to one it altered.
#[cfg(feature = "db")]
#[pgls_test_utils::db_test]
async fn snapshot_of_replaced_and_altered_database_objects(test_db: sqlx::PgPool) {
    use sqlx::Executor;
    test_db
        .execute(
            "create table users (id text primary key default 'x', note text);
             comment on table users is 'old'; comment on column users.id is 'old';
             create type address as (street text); create type status as enum ('on');
             create sequence status_seq; create type status_seq as enum ('a');",
        )
        .await
        .unwrap();
    let base = Arc::new(CatalogBase::new(Arc::new(
        Snapshot::load(&test_db).await.unwrap(),
    )));
    let search_path = path(&["public"]);
    let after = |sql: &str| {
        let catalog = catalog_of(Arc::clone(&base), sql, &search_path);
        catalog.snapshot().unwrap()
    };
    let users = |snapshot: &Snapshot| {
        let table = snapshot.tables.iter().find(|table| table.name == "users");
        table.cloned().unwrap()
    };

    let snapshot = after("drop table users; create table users (id text)");
    assert!(users(&snapshot).comment.is_none() && users(&snapshot).id < 0);
    let columns: Vec<_> = snapshot
        .columns
        .iter()
        .filter(|c| c.table_name == "users")
        .collect();
    assert_eq!(columns.len(), 1);
    let id = columns[0];
    assert!(id.is_nullable && !id.is_primary_key && !id.is_unique);
    assert!(id.default_expr.is_none() && id.comment.is_none());
    assert!(
        !snapshot
            .indexes
            .iter()
            .any(|index| index.table_name == "users")
    );

    let snapshot = after("drop table users; create view users as select 1 as id");
    assert_eq!(users(&snapshot).table_kind, crate::TableKind::View);
    // An altered table keeps its properties.
    let snapshot = after("alter table users drop column note");
    assert_eq!(users(&snapshot).comment.as_deref(), Some("old"));

    let attributes = |snapshot: &Snapshot, name: &str| {
        let type_ = snapshot
            .types
            .iter()
            .find(|type_| type_.name == name)
            .unwrap();
        let attrs = type_.attributes.attrs.iter();
        attrs
            .map(|a| (a.name.clone(), a.type_id))
            .collect::<Vec<_>>()
    };
    let snapshot = after("alter type address add attribute zip int");
    let expected = [("street".to_owned(), 25), ("zip".to_owned(), 23)];
    assert_eq!(attributes(&snapshot, "address"), expected);
    let snapshot = after("drop type status; create type status as (a int)");
    assert_eq!(attributes(&snapshot, "status"), [("a".to_owned(), 23)]);
    let status = snapshot
        .types
        .iter()
        .find(|type_| type_.name == "status")
        .unwrap();
    assert!(status.enums.values.is_empty());

    // A sequence and a type can have the same name.
    let snapshot = after("drop type status_seq");
    assert!(snapshot.sequences.iter().any(|s| s.name == "status_seq"));
    let snapshot = after("drop sequence status_seq");
    assert!(snapshot.types.iter().any(|t| t.name == "status_seq"));
}

#[test]
fn drops() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "drop table users;
         create type shape as (x int);
         drop type shape;
         drop function greet;
         drop schema app cascade;",
        &search_path,
    );
    assert_eq!(
        catalog.relation(None, "users", &search_path),
        Lookup::Missing
    );
    assert_eq!(catalog.type_(None, "users", &search_path), Lookup::Missing);
    assert_eq!(catalog.type_(None, "shape", &search_path), Lookup::Missing);
    assert_eq!(
        catalog.functions(None, "greet", &search_path),
        Lookup::Missing
    );
    assert_eq!(catalog.schema("app"), Lookup::Missing);
}

#[test]
fn dropped_schema_hides_database_objects_after_recreation() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "drop schema public cascade; create schema public;",
        &search_path,
    );
    assert_eq!(catalog.schema("public"), Lookup::Found(()));
    assert_eq!(
        catalog.relation(None, "users", &search_path),
        Lookup::Missing
    );
}

/// `ALTER SCHEMA ... RENAME` moves every object of the schema to the new name, the database's
/// and the file's, like [`RenameSchema`] renames the `pg_namespace` row they all point to.
///
/// [`RenameSchema`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/schemacmds.c#L249
/// The lookups of a database type share it with the snapshot, and copy it only when the file
/// renamed its schema: both the lookup by name and by identity then see the new schema.
#[test]
fn types_of_renamed_schemas_are_seen_in_their_new_schema() {
    let mut database = Snapshot::clone(base().snapshot());
    database.types.push(crate::PostgresType {
        id: 100,
        schema: "public".into(),
        name: "status".into(),
        ..Default::default()
    });
    let search_path = path(&["public"]);
    let lookups = |catalog: &Catalog, schema: &str| {
        let by_name = catalog
            .type_(Some(schema), "status", &search_path)
            .found()
            .map(|info| info.schema.clone());
        let by_id = catalog
            .type_by_id(&crate::typing::TypeId::Snapshot(100))
            .found()
            .map(|info| info.schema.clone());
        (by_name, by_id)
    };

    let mut catalog = Catalog::from_snapshot(database);
    assert_eq!(
        lookups(&catalog, "public"),
        (Some("public".to_owned()), Some("public".to_owned()))
    );
    for stmt in pgls_query::parse("alter schema public rename to renamed;")
        .expect("valid sql")
        .stmts()
    {
        catalog.apply(stmt, &search_path, None);
    }
    assert_eq!(
        catalog.type_(Some("public"), "status", &search_path),
        Lookup::Missing
    );
    assert_eq!(
        lookups(&catalog, "renamed"),
        (Some("renamed".to_owned()), Some("renamed".to_owned()))
    );
}

#[test]
fn polymorphic_types_are_found_like_lookups_of_their_names() {
    use crate::typing::Polymorphic;

    let mut database = Snapshot::clone(base().snapshot());
    // `anyrange` and the others are missing from this database.
    for (id, name) in [(2283, "anyelement"), (2277, "anyarray"), (2276, "any")] {
        database.types.push(crate::PostgresType {
            id,
            schema: "pg_catalog".into(),
            name: name.into(),
            ..Default::default()
        });
    }
    let database = Arc::new(CatalogBase::new(Arc::new(database)));
    let by_name = |catalog: &Catalog| {
        Polymorphic::ALL.map(|polymorphic| {
            catalog
                .type_(Some("pg_catalog"), polymorphic.name(), &[])
                .map(|info| info.id.clone())
        })
    };
    let search_path = path(&["public"]);
    for sql in [
        "",
        "create type pg_catalog.anyrange as enum ('a');",
        "drop type pg_catalog.anyelement;",
        "do $$ begin end $$;",
        "alter schema pg_catalog rename to old_catalog;",
        "alter schema app rename to pg_catalog;",
        "alter schema pg_catalog rename to old_catalog; alter schema app rename to pg_catalog;",
        "drop schema pg_catalog;",
    ] {
        let mut catalog = Catalog::from_base(Arc::clone(&database));
        for stmt in pgls_query::parse(sql).expect("valid sql").stmts() {
            catalog.apply(stmt, &search_path, None);
        }
        assert_eq!(catalog.polymorphic_types(), by_name(&catalog), "{sql}");
        let catalog = catalog.best_effort();
        assert_eq!(catalog.polymorphic_types(), by_name(&catalog), "{sql}");
    }
    let catalog = Catalog::without_database();
    assert_eq!(catalog.polymorphic_types(), by_name(&catalog));

    let catalog = Catalog::from_base(database);
    let [any, anyelement, .., last] = catalog.polymorphic_types();
    assert_eq!(
        any,
        Lookup::Found(Some(crate::typing::TypeId::Snapshot(2276)))
    );
    assert_eq!(
        anyelement,
        Lookup::Found(Some(crate::typing::TypeId::Snapshot(2283)))
    );
    assert_eq!(last, Lookup::Missing);
}

#[test]
fn function_lookups_share_the_records_of_the_database() {
    let search_path = path(&["public"]);
    let catalog = Catalog::from_base(base());
    let lookup = || catalog.functions(None, "greet", &search_path).found();
    let (Some(first), Some(second)) = (lookup(), lookup()) else {
        panic!("greet is in the database");
    };
    assert_eq!(first.len(), second.len());
    assert!(
        first
            .iter()
            .zip(&second)
            .all(|(first, second)| Arc::ptr_eq(first, second))
    );
}

#[test]
fn schema_renames_move_their_objects() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table orders (id int);
         create index orders_id_idx on orders (id);
         create function shout(text) returns text language sql as 'select $1';
         drop function greet;
         alter schema public rename to renamed;",
        &search_path,
    );
    assert!(!catalog.is_tainted());
    assert_eq!(catalog.schema("public"), Lookup::Missing);
    assert_eq!(catalog.schema("renamed"), Lookup::Found(()));
    for table in ["users", "orders"] {
        assert_eq!(
            catalog.relation(Some("public"), table, &search_path),
            Lookup::Missing,
            "{table}"
        );
        let relation = catalog.relation(Some("renamed"), table, &search_path);
        assert_eq!(
            relation.found().map(|relation| relation.schema),
            Some("renamed".to_owned()),
            "{table}"
        );
    }
    assert_eq!(
        column_names(&catalog, Some("renamed"), "users", &search_path),
        Some(vec!["id".to_owned(), "name".to_owned()])
    );
    for index in ["users_name_idx", "orders_id_idx"] {
        assert_eq!(
            catalog.index(Some("public"), index, &search_path),
            Lookup::Missing
        );
        assert_eq!(
            catalog
                .index(Some("renamed"), index, &search_path)
                .found()
                .map(|index| index.schema),
            Some("renamed".to_owned()),
            "{index}"
        );
    }
    let shout = catalog.functions(Some("renamed"), "shout", &search_path);
    assert_eq!(
        shout.found().map(|overloads| overloads[0].schema.clone()),
        Some("renamed".to_owned())
    );
    // The file dropped `greet` before the rename.
    assert_eq!(
        catalog.functions(Some("renamed"), "greet", &search_path),
        Lookup::Missing
    );

    let snapshot = catalog.snapshot().unwrap();
    assert!(
        snapshot
            .schemas
            .iter()
            .any(|schema| schema.name == "renamed")
    );
    assert!(
        !snapshot
            .schemas
            .iter()
            .any(|schema| schema.name == "public")
    );
    assert_eq!(table_columns(&snapshot, "renamed", "users"), ["id", "name"]);
    assert_eq!(table_columns(&snapshot, "renamed", "orders"), ["id"]);
    assert!(table_columns(&snapshot, "public", "users").is_empty());

    // A schema created with the old name is empty.
    let catalog = catalog_after(
        "alter schema public rename to renamed; create schema public;",
        &search_path,
    );
    assert_eq!(
        catalog.relation(Some("public"), "users", &search_path),
        Lookup::Missing
    );
    assert!(
        catalog
            .relation(Some("renamed"), "users", &search_path)
            .found()
            .is_some()
    );

    // Swapping two schemas, and dropping a renamed one.
    let catalog = catalog_after(
        "alter schema public rename to swap;
         alter schema app rename to public;
         alter schema swap rename to app;",
        &search_path,
    );
    assert_eq!(
        catalog.relation(Some("public"), "users", &search_path),
        Lookup::Missing
    );
    assert!(
        catalog
            .relation(Some("app"), "users", &search_path)
            .found()
            .is_some()
    );
    let snapshot = catalog.snapshot().unwrap();
    assert_eq!(table_columns(&snapshot, "app", "users"), ["id", "name"]);
    let catalog = catalog_after(
        "alter schema public rename to renamed; drop schema renamed cascade;",
        &search_path,
    );
    assert_eq!(
        catalog.relation(Some("renamed"), "users", &search_path),
        Lookup::Missing
    );

    // A rollback undoes the rename.
    let catalog = catalog_after(
        "begin; alter schema public rename to renamed; rollback;",
        &search_path,
    );
    assert!(
        catalog
            .relation(Some("public"), "users", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(catalog.schema("renamed"), Lookup::Missing);
}

/// Postgres rejects the rename of a schema that doesn't exist and the rename to a name that does,
/// which change nothing. A rename the catalog can't be sure of still taints it.
#[test]
fn schema_renames_that_postgres_rejects_or_we_cant_follow() {
    let search_path = path(&["public"]);
    for sql in [
        "alter schema missing rename to other;",
        "alter schema public rename to app;",
    ] {
        let catalog = catalog_after(sql, &search_path);
        assert!(!catalog.is_tainted(), "{sql}");
        assert!(
            catalog
                .relation(Some("public"), "users", &search_path)
                .found()
                .is_some(),
            "{sql}"
        );
    }
    for sql in [
        "alter schema pg_catalog rename to other;",
        "alter schema public rename to pg_other;",
    ] {
        assert!(catalog_after(sql, &search_path).is_tainted(), "{sql}");
    }
    // Without a database, we don't know which schemas exist.
    let mut catalog = Catalog::without_database();
    let parsed = pgls_query::parse("alter schema app rename to other;").unwrap();
    for stmt in parsed.stmts() {
        catalog.apply(stmt, &search_path, None);
    }
    assert!(catalog.is_tainted());
}

#[test]
fn function_overloads() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create function greet(a int, b int, c int) returns int language sql as 'select 1';
         create function sum_all(variadic xs int[]) returns int language sql as 'select 1';
         create function pairs(out l int, out r int) returns setof record language sql as 'select 1, 2';
         create function users_of() returns setof users language sql as 'select * from users';
         create procedure p(a int) language sql as 'select 1';
         create aggregate my_agg(int) (sfunc = int4pl, stype = int);",
        &search_path,
    );
    let Lookup::Found(greet) = catalog.functions(None, "greet", &search_path) else {
        panic!("greet is missing");
    };
    assert_eq!(greet.len(), 2);

    let Lookup::Found(sum_all) = catalog.functions(None, "sum_all", &search_path) else {
        panic!("sum_all is missing");
    };
    assert_eq!((sum_all[0].min_args, sum_all[0].max_args), (1, None));

    let Lookup::Found(pairs) = catalog.functions(None, "pairs", &search_path) else {
        panic!("pairs is missing");
    };
    assert!(pairs[0].returns_set);
    let columns: Vec<_> = pairs[0]
        .return_columns
        .iter()
        .flatten()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(columns, ["l", "r"]);

    let Lookup::Found(users_of) = catalog.functions(None, "users_of", &search_path) else {
        panic!("users_of is missing");
    };
    assert_eq!(users_of[0].return_columns.as_ref().unwrap().len(), 2);

    let Lookup::Found(p) = catalog.functions(None, "p", &search_path) else {
        panic!("p is missing");
    };
    assert_eq!(p[0].kind, FunctionKind::Procedure);
    assert!(matches!(
        catalog.functions(None, "my_agg", &search_path),
        Lookup::Found(_)
    ));
}

#[test]
fn dropping_one_of_several_overloads() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create function greet(a int, b int, c int) returns int language sql as 'select 1';
         drop function greet(int, int, int);",
        &search_path,
    );
    let Lookup::Found(greet) = catalog.functions(None, "greet", &search_path) else {
        panic!("greet is missing");
    };
    assert_eq!(greet.len(), 1);
    assert_eq!(greet[0].origin, Origin::Database);

    // With two overloads of the same arity, we can't tell which one was dropped.
    let catalog = catalog_after(
        "create function twice(a int) returns int language sql as 'select 1';
         create function twice(a text) returns int language sql as 'select 1';
         drop function twice(text);",
        &search_path,
    );
    assert_eq!(
        catalog.functions(None, "twice", &search_path),
        Lookup::Unknown
    );
}

#[cfg(feature = "db")]
#[pgls_test_utils::db_test]
async fn dropping_a_signature_that_does_not_exist(test_db: sqlx::PgPool) {
    sqlx::raw_sql("create function hail(text, text) returns text language sql as 'select $1';")
        .execute(&test_db)
        .await
        .unwrap();
    let base = Arc::new(CatalogBase::new(Arc::new(
        Snapshot::load(&test_db).await.unwrap(),
    )));
    let search_path = path(&["public"]);
    let after = |sql: &str, name: &str| {
        catalog_of(base.clone(), sql, &search_path).functions(None, name, &search_path)
    };

    // Postgres skips or rejects these, so the function stays.
    for sql in [
        "drop function if exists hail(int);",
        "drop function if exists hail(text, int);",
        "drop function hail();",
        "alter function hail(int) rename to greeting;",
    ] {
        assert!(after(sql, "hail").found().is_some(), "{sql}");
        assert_eq!(after(sql, "greeting"), Lookup::Missing, "{sql}");
    }
    for sql in [
        "drop function if exists hail(text, text);",
        "drop function hail;",
        "alter function hail(text, text) rename to greeting;",
    ] {
        assert_eq!(after(sql, "hail"), Lookup::Missing, "{sql}");
    }
}

/// The snapshot has no foreign tables, so the catalog doesn't know whether they exist.
#[cfg(feature = "db")]
#[pgls_test_utils::db_test]
async fn renaming_a_foreign_table_of_the_database(test_db: sqlx::PgPool) {
    sqlx::raw_sql(
        "create schema app;
         create foreign data wrapper nothing;
         create server nowhere foreign data wrapper nothing;
         create foreign table ft (id int) server nowhere;",
    )
    .execute(&test_db)
    .await
    .unwrap();
    let base = Arc::new(CatalogBase::new(Arc::new(
        Snapshot::load(&test_db).await.unwrap(),
    )));
    let search_path = path(&["public"]);
    let after = |sql: &str, schema: Option<&str>, name: &str| {
        catalog_of(base.clone(), sql, &search_path).relation(schema, name, &search_path)
    };

    assert_eq!(after("", None, "ft"), Lookup::Unknown);
    for sql in [
        "alter foreign table ft rename to ft2;",
        "alter table public.ft rename to ft2;",
    ] {
        assert_eq!(after(sql, None, "ft2"), Lookup::Unknown, "{sql}");
    }
    let moved = "alter foreign table ft set schema app;";
    assert_eq!(after(moved, Some("app"), "ft"), Lookup::Unknown);
    // A relation that doesn't exist isn't renamed.
    let missing = "alter foreign table nope rename to ft2;";
    assert_eq!(after(missing, None, "ft2"), Lookup::Missing);
}

#[test]
fn range_types_define_constructors() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create type floatrange as range (subtype = float8);",
        &search_path,
    );
    assert!(
        catalog
            .type_(None, "floatrange", &search_path)
            .found()
            .is_some()
    );
    assert!(
        catalog
            .type_(None, "floatmultirange", &search_path)
            .found()
            .is_some()
    );
    let Lookup::Found(constructors) = catalog.functions(None, "floatrange", &search_path) else {
        panic!("constructor is missing");
    };
    assert_eq!(
        (constructors[0].min_args, constructors[0].max_args),
        (2, Some(3))
    );
}

#[test]
fn create_schema_elements_go_into_the_schema() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create schema reporting create table daily (id int) create view recent as select * from daily;",
        &search_path,
    );
    assert_eq!(catalog.schema("reporting"), Lookup::Found(()));
    assert_eq!(
        column_names(&catalog, Some("reporting"), "daily", &search_path).unwrap(),
        ["id"]
    );
    // The view exists, but its columns come from the resolution of its query, and the
    // resolution of `CREATE SCHEMA` has none for its elements.
    assert!(
        catalog
            .relation(Some("reporting"), "recent", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(
        column_names(&catalog, Some("reporting"), "recent", &search_path),
        None
    );
}

#[test]
fn unmodelled_statements_taint_the_catalog() {
    let search_path = path(&["public"]);
    for sql in [
        "do $$ begin create table x (); end $$;",
        "call something();",
        "create extension not_installed;",
    ] {
        let catalog = catalog_after(sql, &search_path);
        assert!(catalog.is_tainted(), "{sql}");
        assert_eq!(
            catalog.relation(None, "x", &search_path),
            Lookup::Unknown,
            "{sql}"
        );
        // Known objects are still found.
        assert!(
            catalog
                .relation(None, "users", &search_path)
                .found()
                .is_some()
        );
    }
}

#[test]
fn composite_types_are_not_missing_relations() {
    let search_path = path(&["public"]);
    let catalog = catalog_after("create type point2 as (x int, y int);", &search_path);
    assert_eq!(
        catalog.relation(None, "point2", &search_path),
        Lookup::Unknown
    );
    let point = catalog.type_(None, "point2", &search_path).found().unwrap();
    assert_eq!(point.attributes.as_ref().unwrap().len(), 2);
}

#[test]
fn class_is_the_first_relation_index_or_composite_type_of_the_name() {
    let search_path = path(&["app", "public"]);
    let catalog = catalog_after(
        "create type app.shared as (x int);
         create sequence public.shared;
         create index users_name_idx on users (name);
         create type app.gone as (x int);
         drop type app.gone;
         create type app.shell;",
        &search_path,
    );
    let class = |schema, name| catalog.class(schema, name, &search_path);
    assert_eq!(
        class(None, "shared"),
        Lookup::Found(ClassKind::CompositeType)
    );
    assert_eq!(
        class(Some("public"), "shared"),
        Lookup::Found(ClassKind::Relation(RelationKind::Other))
    );
    assert_eq!(
        class(None, "users"),
        Lookup::Found(ClassKind::Relation(RelationKind::Table))
    );
    assert_eq!(
        class(None, "users_name_idx"),
        Lookup::Found(ClassKind::Index)
    );
    assert_eq!(class(None, "gone"), Lookup::Unknown);
    assert_eq!(class(None, "shell"), Lookup::Missing);
    assert_eq!(class(None, "nothing"), Lookup::Missing);
}

#[test]
fn if_not_exists_keeps_existing_relations() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table if not exists users (other int);",
        &search_path,
    );
    assert_eq!(
        column_names(&catalog, None, "users", &search_path).unwrap(),
        ["id", "name"]
    );
    assert_eq!(
        catalog
            .relation(None, "users", &search_path)
            .found()
            .unwrap()
            .origin,
        Origin::Database
    );
}

#[test]
fn rollback_restores_the_catalog() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "begin; alter table users rename to people; create table scratch (id int); rollback;",
        &search_path,
    );
    assert!(
        catalog
            .relation(None, "users", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(
        catalog.relation(None, "people", &search_path),
        Lookup::Missing
    );
    assert_eq!(
        catalog.relation(None, "scratch", &search_path),
        Lookup::Missing
    );

    let catalog = catalog_after(
        "begin; create table kept (id int); savepoint s; drop table users; rollback to savepoint s; commit;",
        &search_path,
    );
    assert!(
        catalog
            .relation(None, "users", &search_path)
            .found()
            .is_some()
    );
    assert!(
        catalog
            .relation(None, "kept", &search_path)
            .found()
            .is_some()
    );
}

#[test]
fn chained_transactions_roll_back_on_their_own() {
    let search_path = path(&["public"]);
    for chained in ["commit and chain", "rollback and chain"] {
        let catalog = catalog_after(
            &format!("begin; {chained}; drop table users; create table made (id int); rollback;"),
            &search_path,
        );
        let exists = |name| catalog.relation(None, name, &search_path).found().is_some();
        assert!(exists("users") && !exists("made"), "{chained}");
    }
    // The statements before `COMMIT AND CHAIN` stay.
    let catalog = catalog_after(
        "begin; create table made (id int); commit and chain; drop table made; rollback;",
        &search_path,
    );
    assert!(
        catalog
            .relation(None, "made", &search_path)
            .found()
            .is_some()
    );
}

/// The snapshot doesn't list the TOAST tables.
#[test]
fn toast_tables_are_unknown() {
    let catalog = Catalog::from_base(base());
    let toast = |name| catalog.relation(Some("pg_toast"), name, &[]);
    assert_eq!(toast("pg_toast_1262"), Lookup::Unknown);
    assert_eq!(toast("users"), Lookup::Missing);
}

#[test]
fn rollback_to_nested_savepoints_undoes_their_changes() {
    let search_path = path(&["public"]);
    let exists = |catalog: &Catalog, name: &str| {
        catalog.relation(None, name, &search_path).found().is_some()
    };
    let catalog = catalog_after(
        "begin;
         create table a (id int);
         savepoint s1;
         create table b (id int);
         savepoint s2;
         create table c (id int);
         alter table a rename to a2;
         rollback to savepoint s1;
         create table d (id int);
         rollback to savepoint s1;
         create table e (id int);
         release savepoint s1;
         commit;
         rollback;",
        &search_path,
    );
    // `ROLLBACK TO` keeps the savepoint, so the second one undoes `d`. `ROLLBACK` after `COMMIT`
    // undoes nothing.
    assert!(exists(&catalog, "a"));
    assert!(exists(&catalog, "e"));
    for name in ["a2", "b", "c", "d"] {
        assert!(!exists(&catalog, name), "{name} survived the rollback");
    }

    // `ROLLBACK` returns to `BEGIN` through every savepoint, and restores the flags and the
    // dropped schemas.
    let catalog = catalog_after(
        "begin;
         create table x (id int);
         savepoint s;
         do $$ begin null; end $$;
         drop schema public cascade;
         rollback;",
        &search_path,
    );
    assert!(!catalog.is_tainted());
    assert!(exists(&catalog, "users"));
    assert!(!exists(&catalog, "x"));

    // A rename inside the transaction moves the inheritance edges, and the rollback moves them
    // back: the child still gets the parent's new column.
    let catalog = catalog_after(
        "create table parent (id int);
         create table child () inherits (parent);
         begin;
         alter table parent rename to renamed;
         rollback;
         alter table parent add column extra int;",
        &search_path,
    );
    assert_eq!(
        column_names(&catalog, None, "child", &search_path).unwrap(),
        ["id", "extra"]
    );
}

#[test]
fn rollback_restores_every_inheritance_edge() {
    let search_path = path(&["public"]);
    // Each kind of edge change, rolled back: the parents' later column changes reach exactly the
    // children they had before the transaction.
    let catalog = catalog_after(
        "create table parent (id int);
         create table kept () inherits (parent);
         create table detached () inherits (parent);
         create table dropped () inherits (parent);
         create table renamed () inherits (parent);
         create table other (id int);
         create table dropped_parent (id int);
         create table orphan () inherits (dropped_parent);
         begin;
         create table added () inherits (parent);
         alter table detached no inherit parent;
         drop table dropped;
         alter table renamed rename to renamed_child;
         alter table other inherit parent;
         drop table dropped_parent cascade;
         rollback;
         alter table parent add column extra int;
         alter table dropped_parent add column extra int;",
        &search_path,
    );
    for child in ["kept", "detached", "dropped", "renamed", "orphan"] {
        assert_eq!(
            column_names(&catalog, None, child, &search_path).unwrap(),
            ["id", "extra"],
            "{child}"
        );
    }
    assert_eq!(
        column_names(&catalog, None, "other", &search_path).unwrap(),
        ["id"]
    );
    for gone in ["added", "renamed_child"] {
        assert_eq!(
            catalog.relation(None, gone, &search_path),
            Lookup::Missing,
            "{gone}"
        );
    }
}

#[test]
fn column_changes_make_database_children_unknown() {
    let search_path = path(&["public"]);
    let tables = ["events", "events_2024"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| crate::Table {
            id: i as i64 + 1,
            schema: "public".into(),
            name: name.into(),
            is_inheritance_child: name == "events_2024",
            ..Default::default()
        })
        .collect();
    let cache = Snapshot {
        schemas: vec![schema("public")],
        tables,
        ..Default::default()
    };
    let mut catalog = Catalog::from_snapshot(cache);
    let parsed = pgls_query::parse("alter table events add column at timestamptz").unwrap();
    catalog.apply(parsed.stmts()[0], &search_path, None);
    let child = catalog
        .relation(None, "events_2024", &search_path)
        .found()
        .unwrap();
    assert!(child.columns.is_none());
}

/// Whether each column of a relation is generated.
fn generated_columns(
    catalog: &Catalog,
    name: &str,
    search_path: &[String],
) -> Option<Vec<(String, crate::Generated)>> {
    catalog
        .relation(None, name, search_path)
        .found()
        .and_then(|relation| relation.columns)
        .map(|columns| {
            columns
                .into_iter()
                .map(|column| (column.name, column.generated))
                .collect()
        })
}

#[test]
fn column_of_looks_up_the_column_of_a_range_var() {
    use crate::Generated;
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table items (price int, total int generated always as (price * 2) virtual);",
        &search_path,
    );
    let range_var = |relname: &str| pgls_query::protobuf::RangeVar {
        relname: relname.to_owned(),
        inh: true,
        ..Default::default()
    };
    let generated = |relname: &str, column: &str| {
        catalog
            .column_of(&range_var(relname), column, &search_path)
            .map(|column| column.generated)
    };
    assert_eq!(
        generated("items", "total"),
        Lookup::Found(Generated::Virtual)
    );
    assert_eq!(generated("items", "price"), Lookup::Found(Generated::No));
    assert_eq!(generated("items", "missing"), Lookup::Missing);
    assert_eq!(generated("missing", "total"), Lookup::Missing);
    assert_eq!(
        Catalog::without_database()
            .column_of(&range_var("items"), "total", &search_path)
            .map(|column| column.generated),
        Lookup::Unknown
    );
}

#[test]
fn redeclared_inherited_columns_merge_generated() {
    use crate::Generated;
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table plain_parent (a int, g int);
         create table generated_child (g int generated always as (a * 2) stored) inherits (plain_parent);
         create table generated_parent (a int, g int generated always as (a * 2) stored);
         create table plain_child (g int) inherits (generated_parent);",
        &search_path,
    );
    let expected = Some(vec![
        ("a".to_owned(), Generated::No),
        ("g".to_owned(), Generated::Stored),
    ]);
    assert_eq!(
        generated_columns(&catalog, "generated_child", &search_path),
        expected
    );
    assert_eq!(
        generated_columns(&catalog, "plain_child", &search_path),
        expected
    );
}

#[test]
fn drop_expression_follows_attached_partitions_and_inheritance() {
    use crate::Generated;
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table parent (a int, g int generated always as (a * 2) stored) partition by range (a);
         create table attached (like parent including generated);
         alter table parent attach partition attached for values from (0) to (10);
         create table detached partition of parent for values from (10) to (20);
         alter table parent detach partition detached;
         create table base_t (a int, g int generated always as (a * 2) stored);
         create table inheriting (a int, g int generated always as (a * 2) stored);
         alter table inheriting inherit base_t;
         create table uninherited () inherits (base_t);
         alter table uninherited no inherit base_t;
         alter table parent alter column g drop expression;
         alter table base_t alter column g drop expression;",
        &search_path,
    );
    let g = |name: &str| generated_columns(&catalog, name, &search_path).unwrap()[1].1;
    assert_eq!(g("attached"), Generated::No);
    assert_eq!(g("detached"), Generated::Stored);
    assert_eq!(g("inheriting"), Generated::No);
    assert_eq!(g("uninherited"), Generated::Stored);
}

#[test]
fn children_with_own_columns_keep_dropped_columns() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table parent (a int, b int);
         create table plain_child () inherits (parent);
         create table redeclaring (b int) inherits (parent);
         create table other_parent (b int);
         create table two_parents () inherits (parent, other_parent);
         create table inheriting (a int, b int);
         alter table inheriting inherit parent;
         create table grandchild () inherits (inheriting);
         create table partitioned (a int, b int) partition by range (a);
         create table attached (a int, b int);
         alter table partitioned attach partition attached for values from (0) to (10);
         alter table parent drop column b;
         alter table partitioned drop column b;",
        &search_path,
    );
    let columns = |table| column_names(&catalog, None, table, &search_path);
    assert_eq!(columns("plain_child").unwrap(), ["a"]);
    assert_eq!(columns("attached").unwrap(), ["a"]);
    for table in ["redeclaring", "two_parents", "inheriting", "grandchild"] {
        assert_eq!(columns(table), None, "{table}");
    }
}

#[test]
fn circular_inheritance_is_ignored() {
    let search_path = path(&["public"]);
    // Postgres rejects the `INHERIT` statements. A dropped parent leaves a stale edge behind.
    let catalog = catalog_after(
        "create table a (x int);
         create table b () inherits (a);
         alter table a inherit b;
         alter table b inherit b;
         alter table a add column y int;
         create table p (x int);
         create table c () inherits (p);
         drop table c;
         drop table p;
         create table c (x int);
         create table p () inherits (c);
         alter table c add column y int;",
        &search_path,
    );
    for table in ["a", "b", "c", "p"] {
        assert_eq!(
            column_names(&catalog, None, table, &search_path).unwrap(),
            ["x", "y"]
        );
    }
}

#[test]
fn rejected_inherit_is_ignored() {
    let search_path = path(&["public"]);
    // Postgres rejects all `INHERIT` statements but the last two, so only `accepted` and
    // `accepted_after_add` follow the column added to `p`. The base catalog has no column types,
    // so the spec `unknownColumn/rejected_inherit.sql` covers a column of another type.
    let catalog = catalog_after(
        "create table p (x int);
         create table missing_column (y int);
         alter table missing_column inherit p;
         create table parted (x int) partition by range (x);
         create table of_parted (x int);
         alter table of_parted inherit parted;
         create view v as select 1 as x;
         create table of_view (x int);
         alter table of_view inherit v;
         create table accepted (x int, z int);
         alter table accepted inherit p;
         create table accepted_after_add (z int);
         alter table accepted_after_add add column x int, inherit p;
         alter table p add column w int;
         alter table parted add column w int;",
        &search_path,
    );
    let columns = |table| column_names(&catalog, None, table, &search_path).unwrap();
    assert_eq!(columns("missing_column"), ["y"]);
    assert_eq!(columns("of_parted"), ["x"]);
    assert_eq!(columns("of_view"), ["x"]);
    assert_eq!(columns("accepted"), ["x", "z", "w"]);
    assert_eq!(columns("accepted_after_add"), ["z", "x", "w"]);
}

fn table_columns(snapshot: &Snapshot, schema: &str, table: &str) -> Vec<String> {
    let mut columns: Vec<_> = snapshot
        .columns
        .iter()
        .filter(|column| column.schema_name == schema && column.table_name == table)
        .collect();
    columns.sort_by_key(|column| column.number);
    columns.iter().map(|column| column.name.clone()).collect()
}

#[test]
fn snapshot_without_changes_is_the_database_snapshot() {
    let base = base();
    let catalog = Catalog::from_base(Arc::clone(&base));
    assert!(Arc::ptr_eq(&catalog.snapshot().unwrap(), base.snapshot()));
    assert!(Catalog::without_database().snapshot().is_none());
}

#[test]
fn snapshot_includes_the_changes_of_the_file() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create schema reporting;
         create table reporting.daily (day date, total int8);
         alter table users add column email text;
         alter table users drop column name;
         create type mood as enum ('happy', 'sad');
         create function shout(text) returns text language sql as 'select $1';
         create sequence counter;",
        &search_path,
    );
    let snapshot = catalog.snapshot().unwrap();

    assert!(
        snapshot
            .schemas
            .iter()
            .any(|schema| schema.name == "reporting")
    );
    let daily = snapshot
        .tables
        .iter()
        .find(|table| table.name == "daily")
        .unwrap();
    assert_eq!(daily.schema, "reporting");
    assert!(daily.id < 0);
    assert_eq!(
        table_columns(&snapshot, "reporting", "daily"),
        ["day", "total"]
    );

    // Columns that stay keep their database definition.
    assert_eq!(table_columns(&snapshot, "public", "users"), ["id", "email"]);
    let id = snapshot
        .columns
        .iter()
        .find(|column| column.table_name == "users" && column.name == "id")
        .unwrap();
    assert_eq!(id.table_oid, 1);
    assert_eq!(id.type_id, 25);

    assert!(snapshot.types.iter().any(|type_| type_.name == "mood"));
    assert!(
        snapshot
            .functions
            .iter()
            .any(|function| function.name == "shout")
    );
    assert!(
        snapshot
            .functions
            .iter()
            .any(|function| function.name == "greet")
    );
    assert!(
        snapshot
            .sequences
            .iter()
            .any(|sequence| sequence.name == "counter")
    );
}

#[test]
fn sequence_columns_have_types() {
    use crate::typing::{Type, TypeId};

    let builtin = |id: i64, name: &str| crate::PostgresType {
        id,
        schema: "pg_catalog".into(),
        name: name.into(),
        typtype: "b".into(),
        ..Default::default()
    };
    let snapshot = Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        types: vec![builtin(16, "bool"), builtin(20, "int8")],
        sequences: vec![crate::Sequence {
            id: 3,
            schema: "public".into(),
            name: "database_seq".into(),
        }],
        typing_metadata: true,
        ..Default::default()
    };
    let search_path = path(&["public"]);
    let mut catalog = Catalog::from_snapshot(snapshot);
    let parsed = pgls_query::parse("create sequence file_seq;").expect("valid sql");
    for stmt in parsed.stmts() {
        catalog.apply(stmt, &search_path, None);
    }

    let int8 = Some(Type::Named(TypeId::Snapshot(20)));
    let bool = Some(Type::Named(TypeId::Snapshot(16)));
    for sequence in ["database_seq", "file_seq"] {
        let columns: Vec<_> = catalog
            .relation(None, sequence, &search_path)
            .found()
            .and_then(|relation| relation.columns)
            .unwrap_or_else(|| panic!("columns of {sequence}"))
            .into_iter()
            .map(|column| (column.name, column.ty))
            .collect();
        assert_eq!(
            columns,
            [
                ("last_value".to_owned(), int8.clone()),
                ("log_cnt".to_owned(), int8.clone()),
                ("is_called".to_owned(), bool.clone()),
            ],
            "{sequence}"
        );
    }
}

/// The table of an index, or `None` if the index is not found.
fn index_table(
    catalog: &Catalog,
    schema: Option<&str>,
    name: &str,
    search_path: &[String],
) -> Option<(String, String)> {
    let index = catalog.index(schema, name, search_path).found()?;
    assert_eq!(index.schema, catalog.index_table(&index).found()?.schema);
    Some((index.schema, index.table))
}

#[test]
fn indexes_are_in_the_schema_of_their_table() {
    let search_path = path(&["app", "public"]);
    let catalog = catalog_after(
        "create table app.events (id int); create index events_id_idx on events (id); create index users_id_idx on users (id);",
        &search_path,
    );
    let found = |schema, name| index_table(&catalog, schema, name, &search_path);
    assert_eq!(
        found(None, "users_name_idx"),
        Some(("public".into(), "users".into()))
    );
    assert_eq!(
        found(None, "events_id_idx"),
        Some(("app".into(), "events".into()))
    );
    assert_eq!(
        found(None, "users_id_idx"),
        Some(("public".into(), "users".into()))
    );
    assert_eq!(
        catalog.index(Some("app"), "users_id_idx", &search_path),
        Lookup::Missing
    );
    assert_eq!(catalog.index(None, "nope", &search_path), Lookup::Missing);
    // The snapshot leaves out the indexes of the system catalogs.
    assert_eq!(
        catalog.index(Some("pg_catalog"), "pg_class_oid_index", &search_path),
        Lookup::Unknown
    );

    let catalog = Catalog::without_database();
    assert_eq!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Unknown
    );
}

#[test]
fn indexes_follow_renames_and_drops() {
    let search_path = path(&["public"]);
    let after = |sql| catalog_after(sql, &search_path);
    let found = |catalog: &Catalog, schema, name| index_table(catalog, schema, name, &search_path);

    let catalog = after("alter index users_name_idx rename to users_by_name;");
    assert_eq!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Missing
    );
    assert_eq!(
        found(&catalog, None, "users_by_name"),
        Some(("public".into(), "users".into()))
    );

    let catalog = after("alter table users rename to people;");
    assert_eq!(
        found(&catalog, None, "users_name_idx"),
        Some(("public".into(), "people".into()))
    );

    let catalog = after("alter table users set schema app;");
    assert_eq!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Missing
    );
    assert_eq!(
        found(&catalog, Some("app"), "users_name_idx"),
        Some(("app".into(), "users".into()))
    );

    let catalog = after("drop table users;");
    assert_eq!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Missing
    );

    let catalog = after("drop index public.users_name_idx;");
    assert_eq!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Missing
    );

    let catalog = after(
        "begin; drop index users_name_idx; create index users_id_idx on users (id); rollback;",
    );
    assert!(
        catalog
            .index(None, "users_name_idx", &search_path)
            .found()
            .is_some()
    );
    assert_eq!(
        catalog.index(None, "users_id_idx", &search_path),
        Lookup::Missing
    );
}

#[test]
fn indexes_follow_constraints_and_partitioned_indexes() {
    let search_path = path(&["public"]);
    let after = |sql: &str| catalog_after(sql, &search_path);
    let found = |catalog: &Catalog, name| index_table(catalog, None, name, &search_path);
    let is_found =
        |catalog: &Catalog, name| catalog.index(None, name, &search_path).found().is_some();
    let users = Some(("public".to_string(), "users".to_string()));

    // `USING INDEX` renames the index to the name of the constraint.
    let catalog = after(
        "create unique index users_id_idx on users (id);
         alter table users add constraint users_pkey primary key using index users_id_idx;",
    );
    assert!(!is_found(&catalog, "users_id_idx"));
    assert_eq!(found(&catalog, "users_pkey"), users);
    let catalog = after(
        "create unique index users_id_idx on users (id);
         alter table users add primary key using index users_id_idx;",
    );
    assert_eq!(found(&catalog, "users_id_idx"), users);

    // A constraint may have an index with its name, which `RENAME CONSTRAINT` renames and
    // `DROP CONSTRAINT` drops.
    for sql in [
        "alter table users rename constraint users_name_idx to users_name_key;",
        "alter table users drop constraint users_name_idx;",
    ] {
        let catalog = after(sql);
        assert_eq!(
            catalog.index(None, "users_name_idx", &search_path),
            Lookup::Unknown,
            "{sql}"
        );
    }

    // Dropping the index of a partitioned table drops the partition indexes attached to it.
    let partitions = "create table p (id int) partition by range (id);
         create table p1 partition of p for values from (1) to (10);
         create index p1_id_idx on p1 (id);
         create index p_id_idx on p (id);";
    for drop in [
        "drop index p_id_idx;",
        "alter table p drop constraint p_pkey;",
    ] {
        let catalog = after(&format!("{partitions} {drop}"));
        assert_eq!(
            catalog.index(None, "p1_id_idx", &search_path),
            Lookup::Unknown,
            "{drop}"
        );
    }
    let catalog = after(&format!("{partitions} drop index users_name_idx;"));
    assert!(is_found(&catalog, "p1_id_idx"));
}

#[test]
fn dropping_a_column_drops_the_indexes_that_use_it() {
    let search_path = path(&["public"]);
    let after = |sql: &str| catalog_after(sql, &search_path);
    let index = |catalog: &Catalog, name| catalog.index(None, name, &search_path);
    let state = |catalog: &Catalog, name| match index(catalog, name) {
        Lookup::Found(_) => "found",
        Lookup::Missing => "missing",
        Lookup::Unknown => "unknown",
    };
    let table = "create table t (a int, b int, c int);
         create index t_a_idx on t (a);
         create index t_b_idx on t ((b + 1));
         create index t_qualified_idx on t (abs(t.b));
         create index t_where_idx on t (a) where c > 0;
         create index t_include_idx on t (a) include (c);
         create function whole_row(t) returns int immutable language sql as 'select 1';
         create index t_row_idx on t (whole_row(t));
         create index t_star_idx on t (whole_row(t.*));
         create index t_row_where_idx on t (whole_row(t)) where b > 0;
         create index t_row_star_idx on t (whole_row(row(t.*)::t));
         create index t_row_star_where_idx on t (a) where whole_row(row(t.*)::t) > 0;
         create index t_field_idx on t (((t).b));
         create index t_field_star_idx on t (((t.*).b));
         create index t_quoted_field_idx on t (((\"t\").\"b\"));
         create index t_field_where_idx on t (a) where (t).b > 0;
         create index t_projection_idx on t ((b(t)));";

    // The column of a key, an INCLUDE column, or a column in an expression or the predicate.
    let catalog = after(&format!("{table} alter table t drop column c;"));
    assert_eq!(state(&catalog, "t_where_idx"), "missing");
    assert_eq!(state(&catalog, "t_include_idx"), "missing");
    assert_eq!(state(&catalog, "t_a_idx"), "found");
    assert_eq!(state(&catalog, "t_b_idx"), "found");
    // `t` and `t.*` are the whole row, which adds no column to the index.
    assert_eq!(state(&catalog, "t_row_idx"), "found");
    assert_eq!(state(&catalog, "t_star_idx"), "found");
    assert_eq!(state(&catalog, "t_row_where_idx"), "found");
    let catalog = after(&format!("{table} alter table t drop column b;"));
    assert_eq!(state(&catalog, "t_b_idx"), "missing");
    assert_eq!(state(&catalog, "t_qualified_idx"), "missing");
    assert_eq!(state(&catalog, "t_row_where_idx"), "missing");
    assert_eq!(state(&catalog, "t_row_idx"), "found");
    assert_eq!(state(&catalog, "t_a_idx"), "found");
    // `(t).b` selects the column `b` of the whole row.
    assert_eq!(state(&catalog, "t_field_idx"), "missing");
    assert_eq!(state(&catalog, "t_field_star_idx"), "missing");
    assert_eq!(state(&catalog, "t_quoted_field_idx"), "missing");
    assert_eq!(state(&catalog, "t_field_where_idx"), "missing");
    // `b(t)` is the column `b` too, unless there is a function `b`.
    assert_eq!(state(&catalog, "t_projection_idx"), "unknown");
    // `ROW(t.*)` expands to all columns of the table.
    let catalog = after(&format!("{table} alter table t drop column c;"));
    assert_eq!(state(&catalog, "t_row_star_idx"), "missing");
    assert_eq!(state(&catalog, "t_row_star_where_idx"), "missing");
    assert_eq!(state(&catalog, "t_field_idx"), "found");
    assert_eq!(state(&catalog, "t_field_where_idx"), "found");
    let catalog = after(&format!(
        "{table} alter table t rename column b to x; alter table t drop column x;"
    ));
    assert_eq!(state(&catalog, "t_row_star_idx"), "missing");
    assert_eq!(state(&catalog, "t_field_idx"), "missing");
    let catalog = after(&format!(
        "{table} alter table t drop column if exists nope;"
    ));
    assert_eq!(state(&catalog, "t_a_idx"), "found");

    // The index follows a renamed column.
    let catalog = after(&format!(
        "{table} alter table t rename column a to x; alter table t add column a int;
         alter table t drop column a;"
    ));
    assert_eq!(state(&catalog, "t_a_idx"), "found");
    let catalog = after(&format!(
        "{table} alter table t rename column a to x; alter table t drop column x;"
    ));
    assert_eq!(state(&catalog, "t_a_idx"), "missing");

    // The column is dropped from the children too, unless with ONLY.
    let child = "create table t (a int); create table child (b int) inherits (t);
         create index child_a_idx on child (a);";
    let catalog = after(&format!("{child} alter table t drop column a;"));
    assert_eq!(state(&catalog, "child_a_idx"), "missing");
    let catalog = after(&format!("{child} alter table only t drop column a;"));
    assert_eq!(state(&catalog, "child_a_idx"), "found");
    // Postgres rejects dropping an inherited column, and we don't know which columns of a child
    // are inherited.
    let catalog = after(&format!("{child} alter table child drop column a;"));
    assert_eq!(state(&catalog, "child_a_idx"), "unknown");

    // A child keeps a column that is also its own or inherited from another parent, and so do
    // its own children. We don't know which columns those are.
    let catalog = after(
        "create table p (a int); create table t (a int) inherits (p);
         create index t_a_idx on t (a); alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "t_a_idx"), "unknown");
    let catalog = after(
        "create table p (a int); create table q (a int); create table t () inherits (p, q);
         create index t_a_idx on t (a); alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "t_a_idx"), "unknown");
    let catalog = after(
        "create table p (a int); create table t (a int); alter table t inherit p;
         create index t_a_idx on t (a); alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "t_a_idx"), "unknown");
    let catalog = after(
        "create table p (a int); create table t (a int) inherits (p);
         create table g () inherits (t); create index g_a_idx on g (a);
         alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "g_a_idx"), "unknown");

    // `IF EXISTS` skips a column the table doesn't have, even if a child has one by that name.
    let catalog = after(
        "create table p (a int); create table t (b int) inherits (p);
         create index t_b_idx on t (b); alter table p drop column if exists b;",
    );
    assert_eq!(state(&catalog, "t_b_idx"), "found");
    // If we don't know the columns of the table, it may or may not have the column.
    let catalog = after(
        "create table p (like nope) partition by list (x); create table t (b int, x int);
         create index t_b_idx on t (b); alter table p attach partition t for values in (1);
         alter table p drop column if exists b;",
    );
    assert_eq!(state(&catalog, "t_b_idx"), "unknown");

    // With CASCADE, Postgres also drops the generated columns that use the column, and their
    // indexes. We don't know which columns a generation expression uses.
    let generated = "create table t (a int, b int, g int generated always as (a + 1) stored);
         create index t_g_idx on t (g); create index t_b_idx on t (b);";
    let catalog = after(&format!("{generated} alter table t drop column a cascade;"));
    assert_eq!(state(&catalog, "t_g_idx"), "unknown");
    assert_eq!(state(&catalog, "t_b_idx"), "found");
    let catalog = after(&format!("{generated} alter table t drop column b cascade;"));
    assert_eq!(state(&catalog, "t_b_idx"), "missing");
    let catalog = after(&format!("{generated} alter table t drop column b;"));
    assert_eq!(state(&catalog, "t_g_idx"), "found");

    // A dropped or renamed child no longer inherits under its old name.
    let catalog = after(
        "create table p (a int); create table t () inherits (p); drop table t;
         create table t (a int); create index t_a_idx on t (a); alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "t_a_idx"), "found");
    let catalog = after(
        "create table p (a int); create table t () inherits (p); alter table t rename to u;
         create table t (a int); create index t_a_idx on t (a); alter table p drop column a;",
    );
    assert_eq!(state(&catalog, "t_a_idx"), "found");

    // The snapshot has the columns of the indexes of the database.
    let catalog = after("alter table users drop column id;");
    assert_eq!(state(&catalog, "users_name_idx"), "found");
    let catalog = after("alter table users drop column name;");
    assert_eq!(state(&catalog, "users_name_idx"), "missing");
}

#[test]
fn indexes_with_names_we_dont_know_make_missing_indexes_unknown() {
    let search_path = path(&["public"]);
    for sql in [
        "create index on users (id);",
        "create table t (id int primary key);",
        "create table t (id int, unique (id));",
        "create table t (like users including all);",
        "create table p (id int) partition by range (id); create index p_id_idx on p (id);",
        "alter table users add constraint users_id_key unique (id);",
        "alter table users add column code text unique;",
        "alter table users rename constraint a to b;",
    ] {
        let catalog = catalog_after(sql, &search_path);
        assert_eq!(
            catalog.index(None, "nope", &search_path),
            Lookup::Unknown,
            "{sql}"
        );
    }
    let catalog = catalog_after(
        "create table t (id int); create index t_id_idx on t (id); alter table t add column name text;",
        &search_path,
    );
    assert_eq!(catalog.index(None, "nope", &search_path), Lookup::Missing);
}

#[test]
fn create_index_if_not_exists_skips_names_of_other_relations() {
    let search_path = path(&["public"]);
    let after = |sql| catalog_after(sql, &search_path);
    // Indexes share their namespace with the other relations, so the index is skipped.
    for (sql, name) in [
        ("create index if not exists users on users (id);", "users"),
        (
            "create view v as select 1; create index if not exists v on users (id);",
            "v",
        ),
        (
            "create sequence s; create index if not exists s on users (id);",
            "s",
        ),
        (
            "create type c as (a int); create index if not exists c on users (id);",
            "c",
        ),
    ] {
        assert_eq!(
            after(sql).index(None, name, &search_path),
            Lookup::Missing,
            "{sql}"
        );
    }

    // On a partitioned table, the indexes of the partitions are skipped with it.
    let catalog = after(
        "create table p (id int) partition by range (id); create index if not exists users on p (id);",
    );
    assert_eq!(catalog.index(None, "nope", &search_path), Lookup::Missing);
}

#[test]
fn create_index_if_not_exists_on_partitioned_table_keeps_its_index() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create table p (id int) partition by range (id); create index if not exists p_id_idx on p (id);",
        &search_path,
    );
    assert_eq!(
        index_table(&catalog, None, "p_id_idx", &search_path),
        Some(("public".into(), "p".into()))
    );
    // Its partitions get indexes with generated names.
    assert_eq!(catalog.index(None, "nope", &search_path), Lookup::Unknown);
}

#[test]
fn functions_know_their_volatility() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create function pure() returns int language sql immutable as 'select 1';
         create function plain() returns int language sql as 'select 1';
         create function later() returns int language sql stable as 'select 1';
         alter function later() volatile;
         alter function greet(text, text) immutable;",
        &search_path,
    );
    let volatility = |name| match catalog.functions(None, name, &search_path) {
        Lookup::Found(overloads) => overloads[0].volatility,
        _ => panic!("{name} is not found"),
    };
    assert_eq!(volatility("pure"), Some(Behavior::Immutable));
    assert_eq!(volatility("plain"), Some(Behavior::Volatile));
    assert_eq!(volatility("later"), Some(Behavior::Volatile));
    assert_eq!(volatility("greet"), Some(Behavior::Immutable));
    let snapshot = catalog.snapshot().unwrap();
    let pure = snapshot
        .functions
        .iter()
        .find(|function| function.name == "pure");
    assert_eq!(
        pure.map(|function| function.behavior),
        Some(Behavior::Immutable)
    );
}

#[test]
fn snapshot_includes_indexes_of_the_file() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "create index users_id_idx on users (id); drop index users_name_idx;",
        &search_path,
    );
    let snapshot = catalog.snapshot().unwrap();
    let indexes: Vec<_> = snapshot
        .indexes
        .iter()
        .map(|index| (index.name.as_str(), index.table_name.as_str()))
        .collect();
    assert_eq!(indexes, [("users_id_idx", "users")]);

    // An index of the database follows its renamed column.
    let catalog = catalog_after(
        "alter table users rename column name to renamed;",
        &search_path,
    );
    let snapshot = catalog.snapshot().unwrap();
    let columns: Vec<_> = snapshot
        .indexes
        .iter()
        .map(|index| (index.name.as_str(), index.columns.clone()))
        .collect();
    assert_eq!(
        columns,
        [("users_name_idx", Some(vec!["renamed".to_owned()]))]
    );
    let mut catalog = Catalog::from_snapshot(snapshot);
    let parsed = pgls_query::parse("alter table users drop column renamed;").expect("valid sql");
    for stmt in parsed.stmts() {
        catalog.apply(stmt, &search_path, None);
    }
    assert!(matches!(
        catalog.index(None, "users_name_idx", &search_path),
        Lookup::Missing
    ));
}

#[test]
fn snapshot_lists_changed_database_functions_once() {
    let search_path = path(&["public"]);
    let mut snapshot = Snapshot::clone(base().snapshot());
    snapshot.functions[0].id = 10;
    snapshot.functions[0].definition = Some("select 1".into());
    snapshot.functions.push(crate::Function {
        id: 11,
        schema: "public".into(),
        name: "ping".into(),
        ..Default::default()
    });
    let base = Arc::new(CatalogBase::new(Arc::new(snapshot)));
    let snapshot_after = |sql: &str| {
        let mut catalog = Catalog::from_base(Arc::clone(&base));
        for stmt in pgls_query::parse(sql).expect("valid sql").stmts() {
            catalog.apply(stmt, &search_path, None);
        }
        catalog.snapshot().unwrap()
    };
    let functions = |snapshot: &Snapshot| -> Vec<(String, i64)> {
        let mut functions: Vec<_> = snapshot
            .functions
            .iter()
            .map(|function| {
                (
                    format!("{}.{}", function.schema, function.name),
                    function.id,
                )
            })
            .collect();
        functions.sort();
        functions
    };

    // An altered function keeps its database definition.
    let snapshot = snapshot_after("alter function greet(text, text) immutable;");
    assert_eq!(
        functions(&snapshot),
        [("public.greet".into(), 10), ("public.ping".into(), 11)]
    );
    let greet = &snapshot.functions[0];
    assert_eq!(greet.behavior, Behavior::Immutable);
    assert_eq!(greet.definition.as_deref(), Some("select 1"));

    // A renamed or moved function is listed under its new name only.
    let snapshot = snapshot_after(
        "alter function greet(text, text) rename to hello;
         alter function ping() set schema app;",
    );
    assert_eq!(
        functions(&snapshot),
        [("app.ping".into(), 11), ("public.hello".into(), 10)]
    );

    // A replaced function is the one of the file.
    let snapshot =
        snapshot_after("create or replace function ping() returns int language sql as 'select 1';");
    let ping: Vec<_> = functions(&snapshot)
        .into_iter()
        .filter(|(name, _)| name == "public.ping")
        .collect();
    assert_eq!(ping.len(), 1);
    assert!(ping[0].1 < 0);

    // Dropping one function of a schema keeps the others.
    let snapshot = snapshot_after("drop function ping();");
    assert_eq!(functions(&snapshot), [("public.greet".into(), 10)]);
}

#[test]
fn snapshot_drops_the_expression_of_a_generated_column() {
    let search_path = path(&["public"]);
    let columns = [
        ("price", None, crate::Generated::No),
        (
            "total",
            Some("(price * 2)".into()),
            crate::Generated::Stored,
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, default_expr, generated))| crate::Column {
        name: name.into(),
        table_name: "orders".into(),
        table_oid: 1,
        class_kind: crate::ColumnClassKind::OrdinaryTable,
        number: i as i64 + 1,
        schema_name: "public".into(),
        type_id: 23,
        type_name: Some("int4".into()),
        is_nullable: true,
        is_primary_key: false,
        is_unique: false,
        default_expr,
        generated,
        identity: crate::Identity::No,
        varchar_length: None,
        comment: None,
    })
    .collect();
    let cache = Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        tables: vec![crate::Table {
            id: 1,
            schema: "public".into(),
            name: "orders".into(),
            ..Default::default()
        }],
        columns,
        typing_metadata: true,
        ..Default::default()
    };
    let mut catalog = Catalog::from_snapshot(cache);
    let parsed =
        pgls_query::parse("alter table orders alter column total drop expression").unwrap();
    catalog.apply(parsed.stmts()[0], &search_path, None);

    let snapshot = catalog.snapshot().unwrap();
    let total = snapshot
        .columns
        .iter()
        .find(|column| column.name == "total")
        .unwrap();
    assert_eq!(total.generated, crate::Generated::No);
    assert_eq!(total.default_expr, None);
}

#[test]
fn snapshot_excludes_dropped_objects() {
    let search_path = path(&["public"]);
    let catalog = catalog_after(
        "drop table users; drop function greet; drop schema app;",
        &search_path,
    );
    let snapshot = catalog.snapshot().unwrap();
    assert!(snapshot.tables.is_empty());
    assert!(snapshot.columns.is_empty());
    assert!(snapshot.functions.is_empty());
    assert!(!snapshot.schemas.iter().any(|schema| schema.name == "app"));

    let catalog = catalog_after("alter table users rename to people;", &search_path);
    let snapshot = catalog.snapshot().unwrap();
    let tables: Vec<_> = snapshot.tables.iter().map(|table| &table.name).collect();
    assert_eq!(tables, ["people"]);
    assert_eq!(table_columns(&snapshot, "public", "people"), ["id", "name"]);
}
/// The snapshot of a file with many changes, one line per object with every field.
/// The relation that the query of a view selects from, like `t` in `create view v as select
/// id from t`.
fn view_source(stmt: &pgls_query::NodeEnum) -> Option<&str> {
    let pgls_query::NodeEnum::ViewStmt(view) = stmt else {
        return None;
    };
    let pgls_query::NodeEnum::SelectStmt(select) = view.query.as_deref()?.node.as_ref()? else {
        return None;
    };
    match select.from_clause.first()?.node.as_ref()? {
        pgls_query::NodeEnum::RangeVar(range_var) => Some(&range_var.relname),
        _ => None,
    }
}

#[test]
fn snapshot_of_a_file_with_many_changes() {
    let base = base();
    let mut database = Snapshot::clone(base.snapshot());
    for (i, (schema, name)) in [
        ("pg_catalog", "int4"),
        ("pg_catalog", "int8"),
        ("pg_catalog", "text"),
        ("pg_catalog", "date"),
        ("public", "text"),
        ("public", "status"),
    ]
    .into_iter()
    .enumerate()
    {
        database.types.push(crate::PostgresType {
            id: 100 + i as i64,
            schema: schema.into(),
            name: name.into(),
            ..Default::default()
        });
    }
    database.indexes.push(crate::Index {
        id: 200,
        schema: "public".into(),
        name: "users_name_idx".into(),
        table_name: "users".into(),
        columns: None,
    });
    database.sequences.push(crate::Sequence {
        id: 300,
        schema: "public".into(),
        name: "users_id_seq".into(),
    });
    database.tables.push(crate::Table {
        id: 2,
        schema: "app".into(),
        name: "settings".into(),
        ..Default::default()
    });

    let mut sql = String::from(
        "alter table users add column created_at date;
         alter table users alter column name type int8;
         drop type status;
         create type mood as enum ('happy', 'sad');
         create type point2 as (x int4, y int4);
         drop function greet;
         create function greet(int4) returns text language sql as 'select ''hi''';
         drop sequence users_id_seq;
         create sequence orders_seq;
         create schema reporting;",
    );
    for i in 0..20 {
        sql.push_str(&format!(
            "create table t{i} (id int4, name text, mood mood);
             create index t{i}_name_idx on t{i} (name);
             create function f{i}(a int4, b text) returns int4 language sql as 'select a';
             create view v{i} as select id, name from t{i};"
        ));
        match i % 4 {
            0 => sql.push_str(&format!("drop table t{i} cascade;")),
            1 => sql.push_str(&format!("alter table t{i} rename to renamed_t{i};")),
            2 => sql.push_str(&format!(
                "alter table t{i} drop column name, add column total int8;"
            )),
            _ => sql.push_str(&format!("alter table t{i} set schema reporting;")),
        }
    }
    sql.push_str("drop table users; create table users (id text, point point2);");

    let mut catalog = Catalog::from_snapshot(database);
    let search_path = path(&["public"]);
    for stmt in pgls_query::parse(&sql).expect("valid sql").stmts() {
        // The output columns that the resolution of `create view v{i} as select id, name from
        // t{i}` gives: the columns `id` and `name` of `t{i}`.
        let output = view_source(stmt).and_then(|table| {
            let columns = catalog
                .relation(None, table, &search_path)
                .found()?
                .columns?;
            Some(
                columns
                    .into_iter()
                    .filter(|column| column.name == "id" || column.name == "name")
                    .map(|column| crate::TypedColumn {
                        name: column.name,
                        ty: column.ty,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        catalog.apply(stmt, &search_path, output.as_deref());
    }
    let snapshot = catalog.snapshot().unwrap();

    // The file's objects get their ids in the order of a hash map, which depends on the
    // platform. The ids are written as the object they stand for, and the lines are sorted.
    let mut labels: FxHashMap<i64, String> = FxHashMap::default();
    for table in &snapshot.tables {
        labels.insert(table.id, format!("<table {}.{}>", table.schema, table.name));
    }
    for type_ in &snapshot.types {
        labels.insert(type_.id, format!("<type {}.{}>", type_.schema, type_.name));
    }
    fn label_ids(value: &mut serde_json::Value, labels: &FxHashMap<i64, String>) {
        match value {
            serde_json::Value::Number(number) => {
                if let Some(id) = number.as_i64().filter(|id| *id < 0) {
                    let label = labels.get(&id).map_or("<file id>", String::as_str);
                    *value = label.into();
                }
            }
            serde_json::Value::Array(values) => {
                values.iter_mut().for_each(|value| label_ids(value, labels));
            }
            // In the order of the keys, also when another crate enables `preserve_order`.
            serde_json::Value::Object(fields) => {
                let mut entries: Vec<_> = std::mem::take(fields).into_iter().collect();
                entries.sort_by(|(a, _), (b, _)| a.cmp(b));
                for (key, mut value) in entries {
                    label_ids(&mut value, labels);
                    fields.insert(key, value);
                }
            }
            _ => {}
        }
    }
    fn lines<T: serde::Serialize>(
        name: &str,
        objects: &[T],
        labels: &FxHashMap<i64, String>,
    ) -> String {
        let mut lines: Vec<String> = objects
            .iter()
            .map(|object| {
                let mut object = serde_json::to_value(object).unwrap();
                label_ids(&mut object, labels);
                format!("{name} {object}\n")
            })
            .collect();
        lines.sort();
        lines.concat()
    }
    let rendered = [
        lines("schema", &snapshot.schemas, &labels),
        lines("table", &snapshot.tables, &labels),
        lines("column", &snapshot.columns, &labels),
        lines("type", &snapshot.types, &labels),
        lines("function", &snapshot.functions, &labels),
        lines("index", &snapshot.indexes, &labels),
        lines("sequence", &snapshot.sequences, &labels),
    ]
    .concat();
    insta::assert_snapshot!(rendered);
}

#[cfg(feature = "db")]
mod typing_overlay_tests {
    use super::path;
    use crate::TypeKind;
    use crate::lookup::Lookup;
    use crate::typing::{Type, TypeId};
    use crate::{Catalog, CatalogBase, Snapshot};
    use sqlx::PgPool;
    use std::sync::Arc;

    async fn database_catalog(test_db: &PgPool) -> Catalog {
        let snapshot = Snapshot::load(test_db).await.expect("load snapshot");
        Catalog::from_snapshot(snapshot)
    }

    fn apply(catalog: &mut Catalog, sql: &str, search_path: &[String]) {
        let parsed = pgls_query::parse(sql).expect("valid sql");
        for stmt in parsed.stmts() {
            catalog.apply(stmt, search_path, None);
        }
    }

    fn type_id(catalog: &Catalog, name: &str, path: &[String]) -> TypeId {
        catalog
            .type_(Some("pg_catalog"), name, path)
            .found()
            .and_then(|ty| ty.id.clone())
            .unwrap_or_else(|| panic!("missing pg_catalog.{name}"))
    }

    fn column_type(catalog: &Catalog, table: &str, column: &str, path: &[String]) -> Option<Type> {
        catalog
            .relation(None, table, path)
            .found()?
            .columns?
            .into_iter()
            .find(|item| item.name == column)?
            .ty
    }

    #[pgls_test_utils::db_test]
    async fn created_table_columns_have_type_identities(test_db: PgPool) {
        let path = path(&["public"]);
        let mut catalog = database_catalog(&test_db).await;
        apply(
            &mut catalog,
            "create type mood as enum ('ok');
             create domain positive_int as int check (value > 0);
             create type pair as (left_value int, right_value text);
             create table typed (
               i int, b bigint, t text, v varchar(10), n numeric(5,2), z timestamptz,
               a int[], aa int[][], s serial, bs bigserial, ss smallserial,
               s2 serial2, s4 serial4, s8 serial8,
               m mood, d positive_int, p pair
             );
             create table typed_copy (like typed);
             create table more (value int);
             alter table more alter column value type bigint;
             alter table more rename column value to renamed;",
            &path,
        );
        let expected = [
            ("i", "int4"),
            ("b", "int8"),
            ("t", "text"),
            ("v", "varchar"),
            ("n", "numeric"),
            ("z", "timestamptz"),
            ("a", "_int4"),
            ("aa", "_int4"),
            ("s", "int4"),
            ("bs", "int8"),
            ("ss", "int2"),
            ("s2", "int2"),
            ("s4", "int4"),
            ("s8", "int8"),
        ];
        for (column, pg_type) in expected {
            assert_eq!(
                column_type(&catalog, "typed", column, &path),
                Some(Type::Named(type_id(&catalog, pg_type, &path))),
                "typed.{column}"
            );
        }
        for (column, type_name) in [("m", "mood"), ("d", "positive_int"), ("p", "pair")] {
            let expected = catalog
                .type_(None, type_name, &path)
                .found()
                .unwrap()
                .id
                .clone()
                .unwrap();
            assert_eq!(
                column_type(&catalog, "typed", column, &path),
                Some(Type::Named(expected))
            );
        }
        for (column, pg_type) in expected {
            assert_eq!(
                column_type(&catalog, "typed_copy", column, &path),
                Some(Type::Named(type_id(&catalog, pg_type, &path))),
                "LIKE copied {column}"
            );
        }
        assert_eq!(
            column_type(&catalog, "more", "renamed", &path),
            Some(Type::Named(type_id(&catalog, "int8", &path)))
        );
        let mood = catalog.type_(None, "mood", &path).found().unwrap();
        let mood_id = mood.id.clone().unwrap();
        assert_eq!(mood.kind, Some(TypeKind::Enum));
        assert_eq!(mood.category, Some('E'));
        let mood_array = catalog.type_(None, "_mood", &path).found().unwrap();
        assert_eq!(mood_array.element, Some(mood_id.clone()));
        assert_eq!(mood.array, mood_array.id);
        let domain = catalog.type_(None, "positive_int", &path).found().unwrap();
        assert_eq!(domain.kind, Some(TypeKind::Domain));
        assert_eq!(domain.base, Some(type_id(&catalog, "int4", &path)));
        let pair = catalog.type_(None, "pair", &path).found().unwrap();
        assert_eq!(pair.kind, Some(TypeKind::Composite));
        assert_eq!(pair.category, Some('C'));
        assert_eq!(pair.attributes.as_ref().unwrap().len(), 2);

        let original_id = mood.id.clone().unwrap();
        apply(
            &mut catalog,
            "alter type mood rename to feeling; alter type feeling set schema public;",
            &path,
        );
        assert_eq!(
            catalog
                .type_(Some("public"), "feeling", &path)
                .found()
                .unwrap()
                .id,
            Some(original_id.clone())
        );
        apply(
            &mut catalog,
            "drop type feeling; create type feeling as enum ('new');",
            &path,
        );
        assert_ne!(
            catalog.type_(None, "feeling", &path).found().unwrap().id,
            Some(original_id)
        );
    }

    #[pgls_test_utils::db_test]
    async fn undeterminable_polymorphic_results_are_not_created(test_db: PgPool) {
        let path = path(&["public"]);
        let mut catalog = database_catalog(&test_db).await;
        // Postgres rejects the first three.
        apply(
            &mut catalog,
            "create function p1(x anyelement) returns anyrange language sql as 'select null';
             create function p2(x anycompatible) returns anycompatiblerange language sql as 'select null';
             create function p3(x int, out y anyelement) language sql as 'select null';
             create function p4(x anyrange) returns anyarray language sql as 'select null';
             create function p5(x anyelement, out y anyarray) language sql as 'select null';",
            &path,
        );
        for name in ["p1", "p2", "p3"] {
            assert!(
                matches!(catalog.functions(None, name, &path), Lookup::Missing),
                "{name}"
            );
        }
        for name in ["p4", "p5"] {
            assert!(
                matches!(catalog.functions(None, name, &path), Lookup::Found(_)),
                "{name}"
            );
        }
    }

    #[pgls_test_utils::db_test]
    async fn overload_mutations_keep_signature_identity_and_invalidation(test_db: PgPool) {
        let path = path(&["public"]);
        let mut catalog = database_catalog(&test_db).await;
        apply(
            &mut catalog,
            "create function overlay_f(a int, b text default 'x', variadic c int[] default '{}') returns setof int language sql as 'select 1';
             create function overlay_f(a bigint) returns bigint language sql as 'select 1';
             create function overlay_out(out a int, out b text) returns record language sql as 'select 1, ''x''';",
            &path,
        );
        let Lookup::Found(candidates) = catalog.functions(None, "overlay_f", &path) else {
            panic!("functions missing")
        };
        assert_eq!(candidates.len(), 2);
        let first = candidates.iter().find(|f| f.returns_set).unwrap();
        assert!(first.returns_set);
        let signature = first.signature.as_ref().unwrap();
        assert_eq!(signature.arguments.len(), 3);
        assert_eq!(signature.input_defaults, 2);
        assert_eq!(
            signature.variadic_element,
            Some(type_id(&catalog, "int4", &path))
        );
        apply(
            &mut catalog,
            "create or replace function overlay_f(a int, b text default 'y', variadic c int[] default '{}') returns setof int language sql as 'select 1';
             drop function overlay_f(bigint);
             alter function overlay_f(int, text, variadic int[]) rename to renamed_f;",
            &path,
        );
        assert!(matches!(
            catalog.functions(None, "overlay_f", &path),
            Lookup::Missing
        ));
        let Lookup::Found(renamed) = catalog.functions(None, "renamed_f", &path) else {
            panic!("renamed overload missing")
        };
        assert_eq!(renamed.len(), 1);
        assert_eq!(renamed[0].signature.as_ref().unwrap().arguments.len(), 3);
        let out = catalog
            .functions(None, "overlay_out", &path)
            .found()
            .unwrap();
        assert_eq!(out[0].return_columns.as_ref().unwrap().len(), 2);
        assert!(out[0].signature.as_ref().unwrap().return_type.is_none());
    }

    #[pgls_test_utils::db_test]
    async fn ddl_invalidation_is_typed(test_db: PgPool) {
        let path = path(&["public"]);
        let mut catalog = database_catalog(&test_db).await;
        // The typed columns of views and `CREATE TABLE AS` come from the resolver, see
        // `pgls_resolve`'s `derived_columns_are_typed`.
        apply(
            &mut catalog,
            "create cast (int as text) with inout;
             create operator public.## (leftarg = int, rightarg = int, function = int4pl);",
            &path,
        );
        assert!(matches!(
            catalog.cast(
                &type_id(&catalog, "int4", &path),
                &type_id(&catalog, "text", &path)
            ),
            Lookup::Unknown
        ));
        // The operator gets the argument and result types of `int4pl`.
        let operators = |catalog: &Catalog| {
            catalog.operator_candidates(Some("public"), "##", crate::OperatorKind::Infix, &path)
        };
        let int4 = Some(type_id(&catalog, "int4", &path));
        let described = operators(&catalog);
        assert!(described.complete);
        assert_eq!(
            described
                .items
                .iter()
                .map(|operator| (&operator.left, &operator.right, &operator.result))
                .collect::<Vec<_>>(),
            [(&int4, &int4, &int4)]
        );
        // An operator we can't describe leaves the operators incomplete.
        let mut incomplete = catalog.clone();
        apply(
            &mut incomplete,
            "create operator public.#! (leftarg = int, rightarg = int, function = no_such_function);",
            &path,
        );
        assert!(!operators(&incomplete).complete);
        apply(&mut catalog, "do $$ begin null; end $$;", &path);
        assert!(catalog.is_tainted());
        assert!(!catalog.function_candidates(None, "abs", &path).complete);
    }

    /// Operator typing sees the operators the file leaves after each statement: the shell of a
    /// commutator, the operator that fills it in, and those that `DROP OPERATOR` and
    /// `ALTER OPERATOR` leave.
    #[pgls_test_utils::db_test]
    async fn operator_typing_follows_each_operator_statement(test_db: PgPool) {
        use crate::OperatorKind;
        use crate::typing::{Selection, select_operator};

        let path = path(&["public"]);
        let mut catalog = database_catalog(&test_db).await;
        let int4 = Type::Named(type_id(&catalog, "int4", &path));
        let bool_ = Type::Named(type_id(&catalog, "bool", &path));
        // The result type of `left name right`, by name.
        let typed = |catalog: &Catalog, left: &Type, name: &str, right: &Type| match select_operator(
            catalog,
            None,
            name,
            OperatorKind::Infix,
            Some(left),
            right,
            &path,
        ) {
            Selection::Match(resolved) if resolved.result == Some(bool_.clone()) => "bool",
            Selection::Match(_) => "other",
            Selection::NoMatch => "no operator",
            Selection::Ambiguous => "ambiguous",
            Selection::Unknown => "unknown",
        };
        apply(
            &mut catalog,
            "create schema app;
             create function before(int, bool) returns bool immutable language sql as 'select $2';
             create function after(bool, int) returns bool immutable language sql as 'select $1';
             create operator <%% (leftarg = int, rightarg = bool, function = before, commutator = %%>);",
            &path,
        );
        assert_eq!(typed(&catalog, &int4, "<%%", &bool_), "bool");
        // Postgres rejects the shell: "operator is only a shell".
        assert_eq!(typed(&catalog, &bool_, "%%>", &int4), "unknown");
        assert_eq!(typed(&catalog, &int4, "%%>", &int4), "no operator");

        apply(
            &mut catalog,
            "create operator %%> (leftarg = bool, rightarg = int, function = after, commutator = <%%);",
            &path,
        );
        assert_eq!(typed(&catalog, &bool_, "%%>", &int4), "bool");

        apply(&mut catalog, "drop operator <%% (int, bool);", &path);
        assert_eq!(typed(&catalog, &int4, "<%%", &bool_), "no operator");

        apply(
            &mut catalog,
            "alter operator %%> (bool, int) set (restrict = eqsel, join = eqjoinsel);",
            &path,
        );
        assert_eq!(typed(&catalog, &bool_, "%%>", &int4), "bool");

        apply(
            &mut catalog,
            "alter operator %%> (bool, int) set schema app;",
            &path,
        );
        assert_eq!(typed(&catalog, &bool_, "%%>", &int4), "no operator");
        let app = ["app".to_owned()];
        assert!(matches!(
            select_operator(
                &catalog,
                None,
                "%%>",
                OperatorKind::Infix,
                Some(&bool_),
                &int4,
                &app
            ),
            Selection::Match(_)
        ));
    }

    #[pgls_test_utils::db_test]
    async fn dropping_a_column_drops_the_database_indexes_that_use_it(test_db: PgPool) {
        use sqlx::Executor;

        test_db
            .execute(
                "create table t (a int, b int, c int, d text, e int);
                 create function whole_row(t) returns int immutable language sql as 'select 1';
                 create index t_include_idx on t (a) include (e);
                 create index t_expression_idx on t ((b + 1)) where c > 0;
                 create index t_row_idx on t (whole_row(t));
                 alter table t add constraint t_pkey primary key (d);
                 create table x (
                   r int4range, a int, b int, c int,
                   constraint x_expression_excl exclude using gist (int4range(a, b) with &&),
                   constraint x_predicate_excl exclude using gist (r with &&) where (c > 0)
                 );
                 create table g (a int, b int, g int generated always as (a + 1) stored);
                 create index g_g_idx on g (g);
                 create index g_b_idx on g (b);",
            )
            .await
            .unwrap();
        let base = Arc::new(CatalogBase::new(Arc::new(
            Snapshot::load(&test_db).await.expect("load snapshot"),
        )));
        let path = path(&["public"]);
        let state = |sql: &str, index: &str| {
            let mut catalog = Catalog::from_base(Arc::clone(&base));
            apply(&mut catalog, sql, &path);
            match catalog.index(None, index, &path) {
                Lookup::Found(_) => "found",
                Lookup::Missing => "missing",
                Lookup::Unknown => "unknown",
            }
        };

        // An `INCLUDE` column, columns in an expression and the predicate, and the key of a
        // constraint, whose index depends on the constraint instead of the column.
        assert_eq!(
            state("alter table t drop column e;", "t_include_idx"),
            "missing"
        );
        assert_eq!(
            state("alter table t drop column b;", "t_expression_idx"),
            "missing"
        );
        assert_eq!(
            state("alter table t drop column c;", "t_expression_idx"),
            "missing"
        );
        assert_eq!(state("alter table t drop column d;", "t_pkey"), "missing");
        assert_eq!(
            state("alter table t drop column a;", "t_expression_idx"),
            "found"
        );
        assert_eq!(state("alter table t drop column a;", "t_pkey"), "found");
        // A whole-row reference depends on the table, not on its columns, so Postgres keeps the
        // index.
        assert_eq!(state("alter table t drop column a;", "t_row_idx"), "found");

        // A column in an expression or the predicate of an exclusion constraint makes `DROP
        // COLUMN` fail without CASCADE, and drops the constraint and its index with it.
        assert_eq!(
            state("alter table x drop column a;", "x_expression_excl"),
            "unknown"
        );
        assert_eq!(
            state("alter table x drop column c;", "x_predicate_excl"),
            "unknown"
        );
        // With CASCADE, Postgres also drops the generated columns that use the column.
        assert_eq!(
            state("alter table g drop column a cascade;", "g_g_idx"),
            "unknown"
        );
        assert_eq!(
            state("alter table g drop column a cascade;", "g_b_idx"),
            "found"
        );
    }
}

/// A snapshot with codes we don't know, as a snapshot from a newer Postgres, or edited
/// by hand, may have them.
fn snapshot_with_unknown_codes() -> Snapshot {
    let type_ = |id: i64, name: &str, typtype: &str| crate::PostgresType {
        id,
        schema: "pg_catalog".into(),
        name: name.into(),
        typtype: typtype.into(),
        ..Default::default()
    };
    let argument = |mode: &str| crate::FunctionArg {
        mode: mode.into(),
        name: "x".into(),
        type_id: 23,
        has_default: Some(false),
    };
    let function = |name: &str, kind, mode: &str| crate::Function {
        schema: "public".into(),
        name: name.into(),
        kind,
        args: crate::FunctionArgs {
            args: vec![argument(mode)],
        },
        ..Default::default()
    };
    let operator = |oid: i64, name: &str, kind: &str| crate::PostgresOperator {
        oid,
        schema: "pg_catalog".into(),
        name: name.into(),
        kind: kind.into(),
        left: 23,
        right: 23,
        result: 23,
        volatility: "i".into(),
    };
    let cast = |source: i64, target: i64, context: &str| crate::PostgresCast {
        source,
        target,
        context: context.into(),
        method: "f".into(),
    };
    let mut cycle = type_(901, "d1", "d");
    cycle.typbasetype = 902;
    let mut other = type_(902, "d2", "d");
    other.typbasetype = 901;
    let mut array = type_(903, "_a", "b");
    array.is_array = true;
    array.typelem = 904;
    let mut element = type_(904, "_b", "b");
    element.is_array = true;
    element.typelem = 903;
    Snapshot {
        schemas: vec![schema("public"), schema("pg_catalog")],
        types: vec![
            type_(23, "int4", "b"),
            type_(25, "text", "b"),
            type_(900, "future", "x"),
            cycle,
            other,
            array,
            element,
        ],
        functions: vec![
            function("by_mode", crate::ProcKind::Function, "sideways"),
            function("by_kind", crate::ProcKind::Unknown, "in"),
            function("known", crate::ProcKind::Function, "in"),
        ],
        operators: vec![operator(1, "!", "r"), operator(2, "+", "infix")],
        casts: vec![cast(23, 25, "q"), cast(25, 23, "e")],
        typing_metadata: true,
        ..Default::default()
    }
}

#[test]
fn unknown_codes_are_unknown_not_missing() {
    use crate::typing::{CoercionContext, Decision, Type, TypeId, base_type, format_type};

    let catalog = Catalog::from_snapshot(snapshot_with_unknown_codes());
    let search_path = path(&["public"]);
    let id = TypeId::Snapshot;

    assert_eq!(catalog.cast(&id(23), &id(25)), Lookup::Unknown);
    assert!(matches!(
        catalog.cast(&id(25), &id(23)),
        Lookup::Found(cast) if cast.context == CoercionContext::Explicit
    ));
    assert_eq!(catalog.cast(&id(23), &id(23)), Lookup::Missing);

    let infix = crate::OperatorKind::Infix;
    assert!(
        !catalog
            .operator_candidates(None, "!", infix, &search_path)
            .complete
    );
    assert!(
        catalog
            .operator_candidates(None, "+", infix, &search_path)
            .complete
    );

    assert_eq!(catalog.type_by_id(&id(900)).found().unwrap().kind, None);
    assert_eq!(base_type(&catalog, &id(901)), Decision::Unknown);
    assert_eq!(format_type(&catalog, &Type::Named(id(903))), None);

    for name in ["by_mode", "by_kind"] {
        let function = &catalog.functions(None, name, &search_path).found().unwrap()[0];
        assert_eq!(function.signature, None, "{name}");
        assert_eq!((function.min_args, function.max_args), (0, None), "{name}");
    }
    let known = &catalog
        .functions(None, "known", &search_path)
        .found()
        .unwrap()[0];
    assert_eq!((known.min_args, known.max_args), (1, Some(1)));
}

#[test]
fn snapshot_json_keeps_its_codes() {
    let json = serde_json::to_string(&snapshot_with_unknown_codes()).unwrap();
    for code in [
        r#""typtype":"d""#,
        r#""context":"e""#,
        r#""method":"f""#,
        r#""kind":"infix""#,
        r#""mode":"in""#,
        r#""kind":"Function""#,
    ] {
        assert!(json.contains(code), "{code} in {json}");
    }
    let read: Snapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&read).unwrap(), json);

    // Codes of a newer Postgres don't make the whole snapshot invalid.
    let json = json
        .replacen(r#""kind":"Function""#, r#""kind":"Routine""#, 1)
        .replacen(r#""mode":"in""#, r#""mode":"sideways""#, 1);
    let read: Snapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(read.functions[0].kind, crate::ProcKind::Unknown);
    assert_eq!(read.functions[1].args.args[0].mode(), None);
}

/// A JSON snapshot without the typing metadata, as versions before 0.27 exported it, doesn't
/// load: the error says how to export it again.
#[test]
fn snapshot_json_needs_the_typing_metadata() {
    let json = serde_json::to_string(&snapshot_with_unknown_codes()).unwrap();
    assert!(Snapshot::from_json(&json).is_ok());

    let error = Snapshot::from_json(r#"{"schemas": []}"#).unwrap_err();
    assert!(
        error.contains("postgres-language-server schema-export"),
        "{error}"
    );
    assert!(
        Snapshot::from_json("not json")
            .unwrap_err()
            .starts_with("Invalid schema JSON")
    );
}

/// A database with the schemas `public` and `app`, the types `int4` and `bool`, the operator
/// `public.=== (int4, int4)` and the shell operator `public.=!= (int4, int4)`, for operators.
fn operator_catalog_after(sql: &str) -> Catalog {
    let builtin = |id: i64, name: &str| crate::PostgresType {
        id,
        schema: "pg_catalog".into(),
        name: name.into(),
        typtype: "b".into(),
        ..Default::default()
    };
    let operator = |oid: i64, name: &str, result: i64, volatility: &str| crate::PostgresOperator {
        oid,
        schema: "public".into(),
        name: name.into(),
        kind: "infix".into(),
        left: 23,
        right: 23,
        result,
        volatility: volatility.into(),
    };
    let snapshot = Snapshot {
        schemas: vec![schema("public"), schema("app"), schema("pg_catalog")],
        types: vec![builtin(16, "bool"), builtin(23, "int4")],
        operators: vec![
            operator(20000, "===", 16, "i"),
            operator(20001, "=!=", 0, ""),
        ],
        typing_metadata: true,
        ..Default::default()
    };
    let mut catalog = Catalog::from_snapshot(snapshot);
    for stmt in pgls_query::parse(sql).expect("valid sql").stmts() {
        catalog.apply(stmt, &path(&["public"]), None);
    }
    catalog
}

/// `CREATE OPERATOR` adds the operator with its argument types, the result type of its function
/// and the function's volatility ([`DefineOperator`]).
///
/// [`DefineOperator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/operatorcmds.c#L67
#[test]
fn created_operators_have_the_signature_of_their_function() {
    use crate::typing::TypeId;
    use crate::{OperatorInfo, OperatorKind};

    let search_path = path(&["public"]);
    let catalog = operator_catalog_after(
        "create function same(int, int) returns bool stable language sql as 'select $1 = $2';
         create function negate(int) returns int immutable language sql as 'select -$1';
         create operator <~> (leftarg = int, rightarg = int, function = same, commutator = <~>);
         create operator public.<~> (rightarg = int4, procedure = public.negate);",
    );
    let operators = |kind| catalog.operator_candidates(None, "<~>", kind, &search_path);
    let infix = operators(OperatorKind::Infix);
    assert!(infix.complete);
    assert_eq!(
        infix.items,
        [OperatorInfo {
            oid: 0,
            schema: "public".into(),
            name: "<~>".into(),
            kind: OperatorKind::Infix,
            left: Some(TypeId::Snapshot(23)),
            right: Some(TypeId::Snapshot(23)),
            result: Some(TypeId::Snapshot(16)),
            volatility: Some(Behavior::Stable),
        }]
    );
    let prefix = operators(OperatorKind::Prefix);
    assert!(prefix.complete);
    assert_eq!(
        prefix
            .items
            .iter()
            .map(|operator| (&operator.left, &operator.result, operator.volatility))
            .collect::<Vec<_>>(),
        [(
            &None,
            &Some(TypeId::Snapshot(23)),
            Some(Behavior::Immutable)
        )]
    );

    // The operators follow a rename of their schema.
    let catalog = operator_catalog_after(
        "create function same(int, int) returns bool stable language sql as 'select $1 = $2';
         create operator <~> (leftarg = int, rightarg = int, function = same);
         alter schema public rename to renamed;",
    );
    let renamed =
        catalog.operator_candidates(Some("renamed"), "<~>", OperatorKind::Infix, &search_path);
    assert!(renamed.complete);
    assert_eq!(
        renamed
            .items
            .iter()
            .map(|operator| operator.schema.as_str())
            .collect::<Vec<_>>(),
        ["renamed"]
    );

    // Operators we can't describe leave the operators incomplete: an unknown function or type,
    // and a function without those argument types.
    for sql in [
        "create operator <~> (leftarg = int, rightarg = int, function = missing);",
        "create operator <~> (leftarg = int, rightarg = unknown_type, function = same);",
        "create operator <~> (leftarg = int, rightarg = bool, function = same);",
    ] {
        let catalog = operator_catalog_after(&format!(
            "create function same(int, int) returns bool language sql as 'select $1 = $2'; {sql}"
        ));
        assert!(
            !catalog
                .operator_candidates(None, "<~>", OperatorKind::Infix, &search_path)
                .complete,
            "{sql}"
        );
    }
}

/// The operators with a name that the catalog lists, by `(schema, left, right, shell)`, and
/// whether they are all of them.
type ListedOperators = (Vec<(String, Option<i64>, Option<i64>, bool)>, bool);

fn listed_operators(catalog: &Catalog, name: &str) -> ListedOperators {
    use crate::OperatorKind;
    use crate::typing::TypeId;

    let id = |ty: &Option<TypeId>| match ty {
        Some(TypeId::Snapshot(id)) => Some(*id),
        _ => None,
    };
    let mut items = Vec::new();
    let mut complete = true;
    for kind in [OperatorKind::Infix, OperatorKind::Prefix] {
        let candidates = catalog.operator_candidates(None, name, kind, &path(&["public", "app"]));
        complete &= candidates.complete;
        items.extend(candidates.items.iter().map(|operator| {
            (
                operator.schema.clone(),
                id(&operator.left),
                id(&operator.right),
                operator.result.is_none(),
            )
        }));
    }
    (items, complete)
}

/// `CREATE OPERATOR` creates a shell operator for a commutator or negator that doesn't exist,
/// unless it is the operator itself ([`OperatorCreate`], [`get_other_operator`]). A later
/// `CREATE OPERATOR` fills in the shell.
///
/// [`OperatorCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L321
/// [`get_other_operator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L622
#[test]
fn commutators_and_negators_that_dont_exist_are_shells() {
    let functions = "create function same(int, int) returns bool language sql as 'select $1 = $2';
         create function before(int, bool) returns bool language sql as 'select true';
         create function after(bool, int) returns bool language sql as 'select true';
         create function plus(int, int) returns int language sql as 'select $1 + $2';
         create function negate(int) returns int language sql as 'select -$1';";
    let after = |sql: &str| operator_catalog_after(&format!("{functions} {sql}"));
    let public = |left, right, shell| ("public".to_owned(), left, right, shell);

    // A commutator that doesn't exist is a shell with the argument types swapped, in the
    // schema the name says.
    let catalog = after(
        "create operator <~ (leftarg = int, rightarg = bool, function = before, commutator = ~>);
         create operator <~~ (leftarg = int, rightarg = bool, function = before, commutator = operator(app.~~>));",
    );
    assert_eq!(
        listed_operators(&catalog, "<~"),
        (vec![public(Some(23), Some(16), false)], true)
    );
    assert_eq!(
        listed_operators(&catalog, "~>"),
        (vec![public(Some(16), Some(23), true)], true)
    );
    assert_eq!(
        listed_operators(&catalog, "~~>"),
        (vec![("app".to_owned(), Some(16), Some(23), true)], true)
    );

    // The operator that fills in the shell takes its place.
    let catalog = after(
        "create operator <~ (leftarg = int, rightarg = bool, function = before, commutator = ~>);
         create operator ~> (leftarg = bool, rightarg = int, function = after, commutator = <~);",
    );
    assert_eq!(
        listed_operators(&catalog, "<~"),
        (vec![public(Some(23), Some(16), false)], true)
    );
    assert_eq!(
        listed_operators(&catalog, "~>"),
        (vec![public(Some(16), Some(23), false)], true)
    );
    // So does one that fills in a shell of the database.
    let catalog = after("create operator =!= (leftarg = int, rightarg = int, function = same);");
    assert_eq!(
        listed_operators(&catalog, "=!="),
        (vec![public(Some(23), Some(23), false)], true)
    );

    // A commutator or negator that exists makes no shell.
    let catalog = after(
        "create operator !=== (leftarg = int, rightarg = int, function = same, commutator = ===, negator = ===);",
    );
    assert_eq!(
        listed_operators(&catalog, "==="),
        (vec![public(Some(23), Some(23), false)], true)
    );
    // The commutator is looked up in the search path, and its shell made in the schema where
    // new objects go, even for an operator of another schema.
    let catalog = after(
        "create operator app.<~> (leftarg = int, rightarg = int, function = same, commutator = <~>);",
    );
    assert_eq!(
        listed_operators(&catalog, "<~>"),
        (
            vec![
                public(Some(23), Some(23), true),
                ("app".to_owned(), Some(23), Some(23), false)
            ],
            true
        )
    );

    // An operator that is its own commutator makes no shell, but one with other argument types
    // is another operator.
    let catalog = after(
        "create operator <~> (leftarg = int, rightarg = int, function = same, commutator = <~>);
         create operator <~> (leftarg = int, rightarg = bool, function = before, commutator = <~>);",
    );
    assert_eq!(
        listed_operators(&catalog, "<~>"),
        (
            vec![
                public(Some(23), Some(23), false),
                public(Some(16), Some(23), true),
                public(Some(23), Some(16), false),
            ],
            true
        )
    );

    // A negator that doesn't exist is a shell with the same argument types.
    let catalog = after(
        "create operator <~> (leftarg = int, rightarg = int, function = same, negator = !<~>);",
    );
    assert_eq!(
        listed_operators(&catalog, "!<~>"),
        (vec![public(Some(23), Some(23), true)], true)
    );

    // Postgres rejects these, so they create nothing: an operator that exists, a commutator of a
    // prefix operator, a negator of an operator that doesn't return a boolean, and an operator
    // that is its own negator, also as the shell it fills in.
    for sql in [
        "create operator === (leftarg = int, rightarg = int, function = same, commutator = ~>);",
        "create operator ~ (rightarg = int, function = negate, commutator = ~>);",
        "create operator ~ (leftarg = int, rightarg = int, function = plus, negator = ~>);",
        "create operator ~ (leftarg = int, rightarg = int, function = same, commutator = ~>, negator = ~);",
        "create operator =!= (leftarg = int, rightarg = int, function = same, commutator = ~>, negator = =!=);",
    ] {
        let catalog = after(sql);
        assert_eq!(listed_operators(&catalog, "~>"), (vec![], true), "{sql}");
        assert!(listed_operators(&catalog, "~").1, "{sql}");
        assert!(
            listed_operators(&catalog, "~").0.is_empty()
                && listed_operators(&catalog, "=!=").0 == [public(Some(23), Some(23), true)],
            "{sql}"
        );
    }

    // Without the operators of the database, we don't know whether the commutator exists.
    let catalog = after(
        "do $$ begin null; end $$;
         create operator <~ (leftarg = int, rightarg = bool, function = before, commutator = ~>);",
    );
    assert!(!listed_operators(&catalog, "~>").1);
}

/// `DROP OPERATOR` drops the operator with exactly the argument types it names, the first in
/// the search path ([`LookupOperWithArgs`], [`RemoveOperatorById`]). `ALTER OPERATOR ... SET`
/// changes nothing we model, and `SET SCHEMA` moves the operator ([`AlterOperator`],
/// [`AlterObjectNamespace_internal`]).
///
/// [`LookupOperWithArgs`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_oper.c#L133
/// [`RemoveOperatorById`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/operatorcmds.c#L446
/// [`AlterOperator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/operatorcmds.c#L495
/// [`AlterObjectNamespace_internal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/alter.c#L692
#[test]
fn dropped_altered_and_moved_operators() {
    let functions = "create function same(int, int) returns bool language sql as 'select $1 = $2';
         create function negate(int) returns int language sql as 'select -$1';
         create operator <~> (leftarg = int, rightarg = int, function = same);
         create operator <~> (rightarg = int, function = negate);
         create operator app.<~> (leftarg = int, rightarg = int, function = same);";
    let after = |sql: &str| operator_catalog_after(&format!("{functions} {sql}"));
    let operator = |schema: &str, left, right| (schema.to_owned(), left, right, false);

    // The operator of the first schema of the search path with those argument types.
    let catalog = after("drop operator <~> (int, int);");
    assert_eq!(
        listed_operators(&catalog, "<~>"),
        (
            vec![
                operator("app", Some(23), Some(23)),
                operator("public", None, Some(23))
            ],
            true
        )
    );
    let catalog = after("drop operator app.<~> (int4, int4), <~> (none, int);");
    assert_eq!(
        listed_operators(&catalog, "<~>"),
        (vec![operator("public", Some(23), Some(23))], true)
    );
    // Operators of the database.
    let catalog = after("drop operator === (int, int); drop operator =!= (int, int);");
    assert_eq!(listed_operators(&catalog, "==="), (vec![], true));
    assert_eq!(listed_operators(&catalog, "=!="), (vec![], true));
    // An operator that doesn't exist drops nothing: Postgres rejects it, or skips it with
    // `IF EXISTS`.
    let catalog = after("drop operator if exists <~> (bool, int), === (int, bool);");
    assert_eq!(listed_operators(&catalog, "<~>").0.len(), 3);
    assert_eq!(listed_operators(&catalog, "===").0.len(), 1);
    // We don't know which operator an unknown type names.
    let catalog = after("drop operator <~> (int, unknown_type);");
    assert!(!listed_operators(&catalog, "<~>").1);

    // `ALTER OPERATOR ... SET` and `OWNER TO` change nothing we model.
    let catalog = after(
        "alter operator <~> (int, int) set (restrict = eqsel, join = eqjoinsel, hashes, merges);
         alter operator === (int, int) set (commutator = ===);
         alter operator <~> (int, int) owner to someone;",
    );
    assert!(listed_operators(&catalog, "<~>").1);
    assert!(listed_operators(&catalog, "===").1);

    // `SET SCHEMA` moves the operator, unless one with its argument types is there.
    let catalog = after(
        "alter operator <~> (none, int) set schema app; alter operator === (int, int) set schema app;",
    );
    assert_eq!(
        listed_operators(&catalog, "<~>"),
        (
            vec![
                operator("public", Some(23), Some(23)),
                operator("app", Some(23), Some(23)),
                operator("app", None, Some(23)),
            ],
            true
        )
    );
    assert_eq!(
        listed_operators(&catalog, "==="),
        (vec![operator("app", Some(23), Some(23))], true)
    );
    // Postgres rejects a move to a schema with the operator, one that doesn't exist, and a
    // temporary one.
    for sql in [
        "alter operator <~> (int, int) set schema app;",
        "alter operator <~> (int, int) set schema missing;",
        "alter operator <~> (int, int) set schema pg_temp;",
    ] {
        let catalog = after(sql);
        assert_eq!(listed_operators(&catalog, "<~>").0.len(), 3, "{sql}");
        assert_eq!(listed_operators(&catalog, "<~>").0[0].0, "public", "{sql}");
    }

    // `ROLLBACK` undoes them.
    let catalog = after(
        "begin;
         drop operator === (int, int);
         alter operator <~> (none, int) set schema app;
         create operator <~ (leftarg = int, rightarg = int, function = same, commutator = ~>);
         rollback;",
    );
    assert_eq!(listed_operators(&catalog, "===").0.len(), 1);
    assert_eq!(listed_operators(&catalog, "<~>").0[2].0, "public");
    assert_eq!(listed_operators(&catalog, "~>"), (vec![], true));
}

/// [`Catalog::type_by_id`] finds each type of the file by its identity, like a scan of the types.
mod types_by_id {
    use std::sync::atomic::Ordering;

    use pgls_test_utils::scaling::{CpuTime, LinearTime};

    use super::*;
    use crate::catalog::Entry;
    use crate::lookup::TypeInfo;
    use crate::typing::TypeId;

    /// The type of every identity, from a scan of the types. Fails if two types share one: the
    /// scan of a lookup would find either.
    fn scan(catalog: &Catalog, context: &str) -> FxHashMap<u64, Arc<TypeInfo>> {
        let mut types = FxHashMap::default();
        for entry in catalog.types.values() {
            if let Entry::Defined(info) = entry
                && let Some(TypeId::File(id)) = info.id
            {
                let other = types.insert(id, Arc::clone(info));
                assert_eq!(other, None, "types share the identity {id} after {context}");
            }
        }
        types
    }

    /// Looks up every identity allocated so far, and the next one. Returns how many it found.
    fn assert_like_scan(catalog: &Catalog, context: &str) -> usize {
        let types = scan(catalog, context);
        for id in 0..=catalog.next_file_type_id.load(Ordering::Relaxed) {
            let scanned = types.get(&id).map_or_else(
                || catalog.not_found(),
                |info| Lookup::Found(Arc::clone(info)),
            );
            let by_id = catalog.type_by_id(&TypeId::File(id));
            assert_eq!(by_id, scanned, "type {id} after {context}");
        }
        types.len()
    }

    fn apply(catalog: &mut Catalog, sql: &str) {
        let parsed = pgls_query::parse(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        for stmt in parsed.stmts() {
            catalog.apply(stmt, &path(&["public"]), None);
        }
    }

    /// A small deterministic random number generator (xorshift), so that a failure reproduces.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }

        /// A statement over few names, so that statements often hit the same object, and valid
        /// or not: a rename onto an existing name must not break the index either. `_a` is also
        /// the name of the array type of `a`.
        fn statement(&mut self) -> String {
            const SCHEMAS: &[&str] = &["public", "app", "s1", "s2"];
            const NAMES: &[&str] = &["a", "b", "c", "_a", "__a", "users"];
            let schema = self.pick(SCHEMAS);
            let to_schema = self.pick(SCHEMAS);
            let name = self.pick(NAMES);
            let to = self.pick(NAMES);
            let savepoint = self.pick(&["p", "q"]);
            match self.below(30) {
                0..=2 => format!("create table {schema}.{name} (id int)"),
                3 => format!("create table if not exists {schema}.{name} (id int)"),
                4 => format!("create or replace view {schema}.{name} as select 1 as x"),
                5 => format!("create table {schema}.{name} (x {to_schema}.{to})"),
                6 | 7 => format!("create type {schema}.{name} as enum ('x')"),
                8 => format!("create type {schema}.{name} as (x int)"),
                9 => format!("create domain {schema}.{name} as {to_schema}.{to}"),
                10 => format!("alter type {schema}.{name} add value 'y'"),
                11 => format!("alter type {schema}.{name} add attribute y int"),
                12 | 13 => format!("alter type {schema}.{name} rename to {to}"),
                14 => format!("alter type {schema}.{name} set schema {to_schema}"),
                15 | 16 => format!("alter table {schema}.{name} rename to {to}"),
                17 => format!("alter table {schema}.{name} set schema {to_schema}"),
                18 => format!("alter table {schema}.{name} add column y int"),
                19 => format!("drop table {schema}.{name} cascade"),
                20 => format!("drop type {schema}.{name} cascade"),
                21 => format!("drop schema {schema} cascade"),
                22 => format!("create schema if not exists {schema}"),
                23 => format!("alter schema {schema} rename to {to_schema}"),
                24 => "begin".to_owned(),
                25 => format!("savepoint {savepoint}"),
                26 => format!("rollback to savepoint {savepoint}"),
                27 => format!("release savepoint {savepoint}"),
                28 => "rollback".to_owned(),
                _ => "commit".to_owned(),
            }
        }
    }

    #[test]
    fn agree_with_a_scan_over_random_ddl() {
        const FILES: u64 = 150;
        const STATEMENTS: usize = 80;
        const CHECKPOINTS_MAX: usize = 4;

        let mut found = 0;
        for seed in 1..=FILES {
            let mut rng = Rng(seed);
            let mut catalog = Catalog::from_base(base());
            let mut checkpoints: Vec<(Catalog, usize)> = Vec::new();
            let mut log = format!("seed {seed}:");
            for _ in 0..STATEMENTS {
                // Like the editor walk, which copies the catalog at a checkpoint and resumes from
                // it, while the other copies go on.
                match rng.below(12) {
                    0 if checkpoints.len() < CHECKPOINTS_MAX => {
                        checkpoints.push((catalog.clone(), assert_like_scan(&catalog, &log)));
                    }
                    1 if !checkpoints.is_empty() => {
                        catalog = checkpoints[rng.below(checkpoints.len())].0.clone();
                        log.push_str("\n<resumed>");
                    }
                    _ => {}
                }
                let sql = rng.statement();
                log.push('\n');
                log.push_str(&sql);
                apply(&mut catalog, &sql);
                found += assert_like_scan(&catalog, &log);
            }
            for (checkpoint, types) in &checkpoints {
                assert_eq!(assert_like_scan(checkpoint, &log), *types, "{log}");
            }
        }
        assert!(
            found > 10_000,
            "the statements define too few types: {found}"
        );
    }

    /// The types at the end of the files of `version`, compared after every statement.
    fn regression_types(version: &pgls_postgres_regress::Version) -> usize {
        let snapshot: Snapshot = serde_json::from_str(&version.catalog_json()).unwrap();
        let base = Arc::new(CatalogBase::new(Arc::new(snapshot)));
        let mut found = 0;
        for file in version.files() {
            let mut catalog = Catalog::from_base(Arc::clone(&base));
            for statement in &file.statements {
                let sql = file.sql(statement);
                let Ok(parsed) = pgls_query::parse(sql) else {
                    continue;
                };
                for stmt in parsed.stmts() {
                    catalog.apply(stmt, &path(&["public"]), None);
                }
                assert_like_scan(&catalog, sql);
            }
            found += scan(&catalog, &file.name).len();
        }
        found
    }

    #[test]
    fn agree_with_a_scan_over_the_postgres_regression_files() {
        let versions = pgls_postgres_regress::versions();
        std::thread::scope(|scope| {
            let threads: Vec<_> = versions
                .iter()
                .map(|version| (version.major, scope.spawn(|| regression_types(version))))
                .collect();
            for (major, thread) in threads {
                let found = thread.join().unwrap();
                assert!(found > 500, "Postgres {major}: only {found} types");
            }
        });
    }

    #[test]
    fn lookups_of_every_type_take_linear_time() {
        LinearTime::new(
            "looking up each type of a file by identity",
            |tables| {
                let mut catalog = Catalog::from_base(base());
                let parsed = pgls_query::parse("create table t (id int)").unwrap();
                let Some(pgls_query::NodeEnum::CreateStmt(create)) = parsed.into_root() else {
                    panic!("not a table");
                };
                for i in 0..tables {
                    let mut create = create.clone();
                    create.relation.as_mut().unwrap().relname = format!("t{i}");
                    let stmt = pgls_query::NodeEnum::CreateStmt(create);
                    catalog.apply(&stmt, &path(&["public"]), None);
                }
                catalog
            },
            |catalog| {
                let types = catalog.next_file_type_id.load(Ordering::Relaxed);
                let start = CpuTime::now();
                let found = (1..types)
                    .filter(|id| catalog.type_by_id(&TypeId::File(*id)).found().is_some())
                    .count();
                let elapsed = start.elapsed();
                assert_eq!(found as u64, types - 1);
                elapsed
            },
        )
        .assert();
    }
}
