#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

//! Hover on the parameters and variables of functions, in their bodies, without a database.

use std::sync::Arc;

use pgls_catalog::{Catalog, Schema, Session, Snapshot};
use pgls_hover::{OnHoverParams, on_hover};
use pgls_resolve::{FunctionContext, Reference, ResolveParams, resolve};
use pgls_text_size::TextSize;
use pgls_walk::AnalysedFileContext;

/// A `CREATE FUNCTION` with the cursor in it, hovered like the workspace does: in the innermost
/// statement of its body at the cursor, or on the statement itself.
struct FunctionHover {
    sql: String,
    position: TextSize,
    /// The statements of the file before the function.
    before: &'static str,
    /// The statements of the file after the function, like its `CREATE TRIGGER`.
    after: &'static str,
}

impl FunctionHover {
    /// `query` with `{}` at the cursor.
    fn new(query: &str) -> Self {
        let cursor = query.find("{}").expect("a cursor");
        Self {
            sql: query.replacen("{}", "", 1),
            position: TextSize::new(cursor as u32),
            before: "",
            after: "",
        }
    }

    /// The search path of the file.
    fn search_path() -> Vec<String> {
        vec!["public".to_owned()]
    }

    /// The function in a file, after the statements `before` and before `after`.
    fn in_file(mut self, before: &'static str, after: &'static str) -> Self {
        self.before = before;
        self.after = after;
        self
    }

    /// The catalog that the function sees: a database with only the schema `public`, and the
    /// statements before the function.
    fn catalog(&self) -> Catalog {
        let snapshot = Snapshot {
            schemas: vec![Schema {
                name: "public".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut catalog = Catalog::from_snapshot(Arc::new(snapshot));
        for stmt in pgls_query::parse(self.before).unwrap().stmts() {
            catalog.apply(stmt, &Self::search_path(), None);
        }
        catalog
    }

    /// The statement at the cursor, the cursor in it, its references at the cursor and its
    /// function.
    fn statement(&self) -> (String, TextSize, Vec<Reference>, Option<FunctionContext>) {
        let root = pgls_query::parse(&self.sql).unwrap().into_root().unwrap();
        let after = pgls_query::parse(self.after).unwrap();
        let pgls_query::NodeEnum::CreateFunctionStmt(create_fn) = &root else {
            panic!("a CREATE FUNCTION");
        };
        let embedded = match pgls_query_ext::function_body::Language::of(create_fn) {
            Some(pgls_query_ext::function_body::Language::PlPgSql) => {
                let body = pgls_query_ext::plpgsql_body::PlpgsqlBody::of(&root, &self.sql)
                    .expect("a PL/pgSQL body");
                FunctionContext::plpgsql_statements(&root, &body)
            }
            _ => {
                let context = FunctionContext::from_create_function(create_fn);
                pgls_query_ext::function_body::sql_function_body(&root, &self.sql)
                    .into_iter()
                    .map(|embedded| (embedded, context.clone()))
                    .collect()
            }
        };
        let catalog = self.catalog();
        // The transition tables of the triggers of a trigger function, like the walk gives the
        // statements of its body.
        let stmts: Vec<_> = std::iter::once(&root).chain(after.stmts()).collect();
        let file_context =
            AnalysedFileContext::new(&stmts, catalog.clone(), Session::new(Self::search_path()));
        let transition_tables = embedded
            .iter()
            .find_map(|(_, function)| function.as_ref())
            .filter(|function| {
                function
                    .plpgsql
                    .as_ref()
                    .is_some_and(|scope| scope.names.dml_trigger)
            })
            .and_then(|function| file_context.transition_tables(&function.function_name));
        let at_cursor = |span: Option<pgls_text_size::TextRange>, position| {
            span.is_some_and(|span| span.contains_inclusive(position))
        };
        // The names that the function declares, and that its statements name, also where an
        // expression covers them, like the target of an assignment.
        let plpgsql = embedded.iter().find_map(|(_, function)| {
            function
                .as_ref()
                .filter(|function| function.plpgsql.is_some())
        });
        let declared: Vec<Reference> = plpgsql
            .iter()
            .flat_map(|function| {
                let names = &function.plpgsql.as_ref().unwrap().names;
                names.declarations().chain(names.targets().iter().cloned())
            })
            .filter(|reference| at_cursor(reference.span(), self.position))
            .collect();
        if !declared.is_empty() {
            return (self.sql.clone(), self.position, declared, plpgsql.cloned());
        }
        if let Some((stmt, function)) = embedded
            .iter()
            .rfind(|(stmt, _)| stmt.range.contains_inclusive(self.position))
        {
            let position = stmt
                .offsets
                .to_statement(self.position - stmt.range.start());
            let root = pgls_query::parse(&stmt.sql).unwrap().into_root().unwrap();
            let references = resolve(ResolveParams {
                stmt: &root,
                catalog: &catalog,
                search_path: &Self::search_path(),
                function: function.as_ref(),
                transition_tables: transition_tables.as_deref(),
                sql: Some(&stmt.sql),
                collect_references: true,
                collect_lookups: false,
            })
            .references
            .into_iter()
            .filter(|reference| at_cursor(reference.span(), position))
            .collect();
            return (stmt.sql.clone(), position, references, function.clone());
        }
        (
            self.sql.clone(),
            self.position,
            Vec::new(),
            plpgsql.cloned(),
        )
    }

    fn snapshot(&self) -> String {
        let (sql, position, references, function) = self.statement();
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&sql, None).unwrap();
        let catalog = self.catalog();
        let snapshot = catalog.snapshot().unwrap();
        let hover = on_hover(OnHoverParams {
            position,
            snapshot: &snapshot,
            stmt_sql: &sql,
            ts_tree: &tree,
            references: &references,
            function: function.as_ref(),
            catalog: Some(&catalog),
            search_path: &Self::search_path(),
            sizes: &pgls_hover::NoRelationSizes,
        })
        .unwrap_or_default();

        let mut snapshot = String::from("# Input\n```sql\n");
        let cursor = usize::from(self.position);
        snapshot.push_str(&self.sql[..cursor]);
        snapshot.push('↑');
        snapshot.push_str(&self.sql[cursor..]);
        snapshot.push_str("\n```\n\n# Hover Results\n");
        if hover.is_empty() {
            snapshot.push_str("No hover information found.\n");
        }
        for result in hover {
            snapshot.push_str(&result);
            snapshot.push('\n');
        }
        snapshot
    }
}

macro_rules! hover_test {
    ($name:ident, $query:expr) => {
        hover_test!($name, $query, "", "");
    };
    ($name:ident, $query:expr, $before:expr, $after:expr) => {
        #[test]
        fn $name() {
            insta::with_settings!({ prepend_module_to_snapshot => false }, {
                insta::assert_snapshot!(
                    stringify!($name),
                    FunctionHover::new($query)
                        .in_file($before, $after)
                        .snapshot()
                );
            });
        }
    };
}

const FUNCTION: &str = "create function totals(customer int, out c text) language plpgsql as $$
declare
  total int4 := 0;
  label constant text := 'x';
  r record;
  c1 cursor (p int) for select p;
  c2 refcursor;
begin
  for i in 1..customer loop
    total := total + i;
  end loop;
  <<totals_block>>
  declare
    total numeric := 1;
  begin
    perform total, totals_block.total;
  end;
  for item in c1(1) loop
    perform item;
  end loop;
  if found then
    c := label;
  end if;
end $$";

/// The cursor at the `n`th `needle` of [`FUNCTION`], before its `offset`th byte.
fn at(needle: &str, n: usize, offset: usize) -> String {
    let start = FUNCTION
        .match_indices(needle)
        .nth(n)
        .map(|(start, _)| start)
        .expect("the needle");
    let cursor = start + offset;
    format!("{}{{}}{}", &FUNCTION[..cursor], &FUNCTION[cursor..])
}

hover_test!(
    plpgsql_parameter,
    &at("i in 1..customer", 0, "i in 1..cust".len())
);
hover_test!(plpgsql_variable, &at("total + i", 0, 2));
hover_test!(plpgsql_loop_variable, &at("total + i", 0, "total + ".len()));
hover_test!(
    plpgsql_shadowing_variable,
    &at("perform total", 0, "perform to".len())
);
hover_test!(
    plpgsql_labelled_variable,
    &at("totals_block.total", 0, "totals_block.to".len())
);
hover_test!(
    plpgsql_label_is_not_the_variable,
    &at("totals_block.total", 0, 2)
);
hover_test!(
    plpgsql_loop_record,
    &at("perform item", 0, "perform r".len())
);
hover_test!(plpgsql_constant, &at("c := label", 0, "c := la".len()));
hover_test!(plpgsql_special_variable, &at("if found", 0, "if fo".len()));
hover_test!(plpgsql_declared_variable, &at("total int4", 0, 2));
hover_test!(plpgsql_declared_record, &at("r record", 0, 0));
hover_test!(plpgsql_declared_cursor, &at("c1 cursor", 0, 1));
hover_test!(plpgsql_declared_refcursor, &at("c2 refcursor", 0, 1));
hover_test!(plpgsql_declared_loop_variable, &at("i in 1..", 0, 0));
hover_test!(plpgsql_type_is_not_a_variable, &at("int4 := 0", 0, 1));
hover_test!(plpgsql_declared_parameter, &at("customer int", 0, 2));
hover_test!(plpgsql_declared_out_parameter, &at("c text", 0, 0));
hover_test!(plpgsql_out_parameter, &at("c := label", 0, 0));
hover_test!(
    plpgsql_record_of_a_field,
    "create function f() returns void language plpgsql as $$
declare
  r record;
begin
  for r in select 1 as id loop
    perform r{}.id;
  end loop;
end $$"
);
hover_test!(
    plpgsql_labelled_record_of_a_field,
    "create function f() returns void language plpgsql as $$
<<top>>
declare
  r record;
begin
  for r in select 1 as id loop
    perform top.r{}.id;
  end loop;
end $$"
);
hover_test!(
    plpgsql_parameter_of_a_field,
    "create function f(p pg_class) returns name language plpgsql as $$
begin
  return p{}.relname;
end $$"
);
hover_test!(
    plpgsql_field_of_a_rowtype_variable,
    "create function f() returns int language plpgsql as $$
declare
  it items%rowtype;
begin
  return it.pri{}ce;
end $$",
    "create table items (id int, price numeric);",
    ""
);
hover_test!(
    plpgsql_field_of_a_composite_parameter_as_a_target,
    "create function f(p pair) returns void language plpgsql as $$
begin
  p.ri{}ght_part := 'x';
end $$",
    "create type pair as (left_part int, right_part text);",
    ""
);
hover_test!(
    plpgsql_field_of_a_record_of_unknown_type,
    "create function f() returns void language plpgsql as $$
declare
  r record;
begin
  r.i{}d := 1;
end $$"
);
hover_test!(
    plpgsql_function_name_as_a_label,
    "create function f(n int) returns int language plpgsql as $$
begin
  return f{}.n + 1;
end $$"
);
hover_test!(
    plpgsql_cursor_name_in_its_query,
    "create function f() returns void language plpgsql as $$
declare
  c cursor (p int) for select c{}.p;
begin
end $$"
);
hover_test!(
    plpgsql_alias_of_a_variable,
    "create function f() returns int language plpgsql as $$
declare
  total int := 0;
begin
  declare
    t alias for total;
  begin
    return t{} + 1;
  end;
end $$"
);
hover_test!(
    plpgsql_column_of_a_table_in_a_trigger_function,
    "create function orders_added() returns trigger language plpgsql as $$
begin
  perform tot{}al from (select * from orders) as o;
  return null;
end $$",
    // With the transition tables of its trigger, `orders` is the table, so `total` is a column of
    // the subquery. Without them, `orders` may be a transition table, and the hover would guess
    // from the grammar. The database has no types, so the column's type is unknown.
    "create table orders (id int, total numeric); create table invoices (id int, total int);",
    "create trigger orders_added after insert on orders
  referencing new table as new_orders for each statement execute function orders_added();"
);
hover_test!(
    sql_function_parameter,
    "create function add_one(n int) returns int language sql as $$ select n{} + 1 $$"
);
hover_test!(
    sql_function_numbered_parameter,
    "create function add_one(int) returns int language sql as $$ select $1{} + 1 $$"
);
hover_test!(
    plpgsql_trigger_variable,
    "create function f() returns trigger language plpgsql as $$
begin
  if tg_o{}p = 'INSERT' then
    return new;
  end if;
  return null;
end $$"
);
hover_test!(
    plpgsql_trigger_arguments,
    "create function f() returns trigger language plpgsql as $$
begin
  raise notice '%', tg_ar{}gv[0];
  return null;
end $$"
);
hover_test!(
    plpgsql_trigger_relation,
    "create function f() returns trigger language plpgsql as $$
begin
  raise notice '%', tg_rel{}id::regclass;
  return null;
end $$"
);
hover_test!(
    plpgsql_event_trigger_variable,
    "create function f() returns event_trigger language plpgsql as $$
begin
  raise notice '%', tg_t{}ag;
end $$"
);
