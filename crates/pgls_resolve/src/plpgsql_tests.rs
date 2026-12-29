//! The SQL statements and expressions of PL/pgSQL functions, resolved with the names in scope.

use std::{fmt::Write, sync::Arc, time::Instant};

use pgls_catalog::typing::Type;
use pgls_catalog::{Catalog, CatalogBase, PostgresType, Snapshot};
use pgls_postgres_regress::Verdict;
use pgls_query::{NodeEnum, protobuf::PLpgSqlExpr};
use pgls_query_ext::{function_body::EmbeddedKind, plpgsql_body::PlpgsqlBody};

use super::tests::database;
use super::*;

/// One expression of a PL/pgSQL function, as SQL that Postgres' parser reads, with the names in
/// scope.
struct Expression {
    sql: String,
    /// Whether the expression is a whole SQL statement.
    statement: bool,
    function: FunctionContext,
}

/// `parse_mode` of [`PLpgSqlExpr`]: an expression (`RAW_PARSE_PLPGSQL_EXPR`), parsed like the
/// select list of a `SELECT`, and the assignments `target := expression`
/// (`RAW_PARSE_PLPGSQL_ASSIGN1` to `3`).
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/parser.h#L41
const PARSE_EXPRESSION: i32 = 2;
const PARSE_ASSIGNMENTS: std::ops::RangeInclusive<i32> = 3..=5;

impl Expression {
    /// The expressions of the PL/pgSQL function that `stmt` creates, parsed from `sql`.
    fn all(stmt: &NodeEnum, sql: &str) -> Vec<Expression> {
        let body = PlpgsqlBody::of(stmt, sql).expect("a PL/pgSQL body");
        Self::of(stmt, &body)
    }

    /// The expressions of the function of `body`, the body of `stmt`, which compiles.
    fn of(stmt: &NodeEnum, body: &PlpgsqlBody) -> Vec<Expression> {
        let function = body.function().expect("a valid PL/pgSQL function");
        let locations = body.locate(function);
        let scopes = FunctionContext::plpgsql(stmt, body, &locations.variables)
            .expect("a PL/pgSQL function");
        // One scope per expression, in their order.
        let order: Vec<_> = function.expressions().map(std::ptr::from_ref).collect();
        let scoped: Vec<_> = scopes
            .iter()
            .map(|(expr, _)| std::ptr::from_ref(*expr))
            .collect();
        assert_eq!(order, scoped);
        scopes
            .into_iter()
            .filter_map(|(expr, function)| {
                Some(Expression {
                    sql: Self::sql(expr)?,
                    statement: expr.is_statement(),
                    function,
                })
            })
            .collect()
    }

    /// The expression as a statement: statements as they are, expressions as `SELECT`, and
    /// the expression of an assignment without its target.
    fn sql(expr: &PLpgSqlExpr) -> Option<String> {
        match expr.parse_mode {
            _ if expr.is_statement() => Some(expr.query.clone()),
            PARSE_EXPRESSION => Some(format!("SELECT {}", expr.query)),
            mode if PARSE_ASSIGNMENTS.contains(&mode) => {
                let (_, value) = expr
                    .query
                    .split_once(":=")
                    .or_else(|| expr.query.split_once('='))?;
                Some(format!("SELECT {value}"))
            }
            _ => None,
        }
    }

    fn resolve(
        &self,
        catalog: &Catalog,
        search_path: &[String],
        transition_tables: Option<&[TransitionTable]>,
    ) -> Option<Resolution> {
        let stmt = pgls_query::parse(&self.sql).ok()?.into_root()?;
        Some(resolve(ResolveParams {
            stmt: &stmt,
            catalog,
            search_path,
            function: Some(&self.function),
            transition_tables,
            sql: Some(&self.sql),
            collect_references: true,
            collect_lookups: false,
        }))
    }

    /// Applies the expression to `catalog` if it is a statement, like `CREATE TABLE`.
    fn apply(&self, catalog: &mut Catalog, search_path: &[String]) {
        if !self.statement {
            return;
        }
        if let Some(stmt) = pgls_query::parse(&self.sql)
            .ok()
            .and_then(|x| x.into_root())
        {
            crate::apply_resolved(catalog, &stmt, search_path);
        }
    }

    /// The name of the parameter or variable that `reference` references.
    fn name_of(&self, reference: &Reference) -> Option<String> {
        match reference {
            Reference::Parameter { index, .. } => Some(format!(
                "${}",
                self.function.params.get(*index)?.name.clone()?
            )),
            Reference::Variable { index, .. } => {
                let scope = self.function.plpgsql.as_ref()?;
                Some(scope.names.variables.get(*index)?.name.clone())
            }
            Reference::Field { record, name, .. } => {
                Some(format!("{}.{name}", datum_name(&self.function, *record)?))
            }
            _ => None,
        }
    }
}

/// The name of the parameter or variable of `function` at the datum `dno`.
fn datum_name(function: &FunctionContext, dno: usize) -> Option<String> {
    if let Some(param) = function.params.get(dno) {
        return param.name.clone();
    }
    let names = &function.plpgsql.as_ref()?.names;
    let variable = names
        .variables
        .iter()
        .find(|variable| variable.dno == dno)?;
    Some(variable.name.clone())
}

/// A PL/pgSQL function in the test database after `setup`.
struct Body<'a> {
    setup: &'a str,
    sql: &'a str,
    /// The test database, `None` for a catalog without a database.
    database: Option<Arc<CatalogBase>>,
    /// The transition tables of the function's triggers, `None` if unknown.
    transition_tables: Option<&'a [TransitionTable]>,
}

impl<'a> Body<'a> {
    fn new(sql: &'a str) -> Self {
        Self::after("", sql)
    }

    fn after(setup: &'a str, sql: &'a str) -> Self {
        Self {
            setup,
            sql,
            database: Some(database()),
            transition_tables: None,
        }
    }

    fn with_transition_tables(mut self, tables: &'a [TransitionTable]) -> Self {
        self.transition_tables = Some(tables);
        self
    }

    /// The function in a database whose `plpgsql.variable_conflict` setting the snapshot read
    /// as `setting`.
    fn with_variable_conflict_setting(mut self, setting: Option<&str>) -> Self {
        let mut snapshot = database().snapshot().as_ref().clone();
        snapshot.version.plpgsql_variable_conflict = setting.map(str::to_owned);
        self.database = Some(Arc::new(CatalogBase::new(Arc::new(snapshot))));
        self
    }

    /// The function in the test database whose types in `pg_catalog` have their kinds: `record`
    /// a pseudo-type, the others base types. It also has the base type `public.citext`, like one
    /// of an extension.
    fn with_type_kinds(mut self) -> Self {
        let mut snapshot = database().snapshot().as_ref().clone();
        for ty in &mut snapshot.types {
            if ty.schema == "pg_catalog" {
                ty.typtype = if ty.name == "record" { "p" } else { "b" }.into();
            }
        }
        snapshot.types.push(PostgresType {
            id: 9100,
            schema: "public".into(),
            name: "citext".into(),
            typtype: "b".into(),
            ..Default::default()
        });
        self.database = Some(Arc::new(CatalogBase::new(Arc::new(snapshot))));
        self
    }

    fn without_database(mut self) -> Self {
        self.database = None;
        self
    }

    /// Each expression's SQL and resolution.
    fn resolve(&self) -> Vec<(Expression, Resolution)> {
        let search_path = vec!["public".to_owned()];
        let mut catalog = self
            .database
            .clone()
            .map_or_else(Catalog::without_database, Catalog::from_base);
        for stmt in pgls_query::parse(self.setup).expect("valid setup").stmts() {
            crate::apply_resolved(&mut catalog, stmt, &search_path);
        }
        let stmt = pgls_query::parse(self.sql)
            .expect("valid sql")
            .into_root()
            .expect("one statement");
        Expression::all(&stmt, self.sql)
            .into_iter()
            .map(|expr| {
                let resolution = expr
                    .resolve(&catalog, &search_path, self.transition_tables)
                    .unwrap_or_else(|| panic!("parse {}", expr.sql));
                (expr, resolution)
            })
            .collect()
    }

    fn findings(&self) -> Vec<FindingKind> {
        self.resolve()
            .into_iter()
            .flat_map(|(_, resolution)| resolution.findings)
            .map(|finding| finding.kind)
            .collect()
    }

    #[track_caller]
    fn assert_valid(&self) {
        let findings: Vec<_> = self
            .resolve()
            .into_iter()
            .filter(|(_, resolution)| !resolution.findings.is_empty())
            .map(|(expr, resolution)| (expr.sql, resolution.findings))
            .collect();
        assert!(findings.is_empty(), "{findings:#?}");
    }

    /// The parameters (`$name`) and variables each expression references, by expression.
    fn references(&self) -> Vec<(String, Vec<String>)> {
        self.resolve()
            .into_iter()
            .map(|(expr, resolution)| {
                let names = resolution
                    .references
                    .iter()
                    .filter_map(|reference| expr.name_of(reference))
                    .collect();
                (expr.sql, names)
            })
            .collect()
    }

    /// The variables visible at each expression, with their types.
    fn visible_variables(&self) -> Vec<(String, Vec<String>)> {
        let stmt = pgls_query::parse(self.sql)
            .expect("valid sql")
            .into_root()
            .expect("one statement");
        Expression::all(&stmt, self.sql)
            .into_iter()
            .map(|expr| {
                let scope = expr.function.plpgsql.as_ref().expect("a PL/pgSQL scope");
                let variables = scope
                    .visible_variables()
                    .into_iter()
                    .map(|variable| match &variable.type_name {
                        Some(type_name) => format!("{} {type_name}", variable.name),
                        None => variable.name.clone(),
                    })
                    .collect();
                (expr.sql, variables)
            })
            .collect()
    }

    /// The types of the output columns of each expression that returns rows.
    fn output_types(&self) -> Vec<Vec<Option<Type>>> {
        self.resolve()
            .into_iter()
            .filter_map(|(_, resolution)| resolution.output?.columns())
            .map(|columns| columns.into_iter().map(|column| column.ty).collect())
            .collect()
    }
}

fn int4() -> Option<Type> {
    Some(Type::Named(pgls_catalog::typing::TypeId::Snapshot(23)))
}

fn int8() -> Option<Type> {
    Some(Type::Named(pgls_catalog::typing::TypeId::Snapshot(20)))
}

fn text() -> Option<Type> {
    Some(Type::Named(pgls_catalog::typing::TypeId::Snapshot(25)))
}

fn conflict(name: &str, relation: &str) -> FindingKind {
    FindingKind::VariableConflict {
        name: name.to_owned(),
        relations: vec![relation.to_owned()],
    }
}

#[test]
fn variables_parameters_and_records_are_in_scope() {
    Body::new(
        "create function f(p_id int8, out total int8) language plpgsql as $$
        declare
          n int := 0;
          r record;
          u users%rowtype;
          t users;
          v users.name%type;
          c cursor (k int8) for select name from users where users.id = k;
        begin
          select count(*) into n from posts where user_id = p_id;
          if found then n := n + 1; end if;
          for r in select users.id, name from users loop
            total := total + r.id;
          end loop;
          for i in 1..n loop perform i; end loop;
          for rec in c(p_id) loop raise notice '%', rec.name; end loop;
          select * into u from users where users.id = p_id;
          select name into v from users where users.id = u.id or users.id = t.id;
          return;
        exception when others then
          raise notice '% % %', sqlstate, sqlerrm, f.p_id;
        end $$",
    )
    .assert_valid();
}

#[test]
fn trigger_variables_are_in_scope() {
    Body::new(
        "create function tg() returns trigger language plpgsql as $$
        begin
          if tg_op = 'INSERT' and tg_table_name = 'users' then
            new.name := lower(new.name);
          end if;
          update posts set title = new.name where user_id = new.id or user_id = old.id;
          raise notice '% %', tg_argv[0], tg_nargs;
          return new;
        end $$",
    )
    .assert_valid();
}

#[test]
fn record_stars_in_values_have_unknown_columns() {
    // `NEW.*` stands for the columns of the row, which aren't known.
    Body::after(
        "create table measurement (city_id int, logdate date, peaktemp int, unitsales int);
         create table measurement_y2007 (city_id int, logdate date, peaktemp int, unitsales int);",
        "create function tg() returns trigger language plpgsql as $$
        begin
          insert into measurement_y2007 (city_id, logdate, peaktemp, unitsales) values (new.*);
          insert into measurement_y2007 values ((new).*);
          return null;
        end $$",
    )
    .assert_valid();
}

#[test]
fn out_parameters_are_variables() {
    // Several `OUT` parameters make PL/pgSQL add a row datum of them, on line -1.
    let body = Body::new(
        "create function f(a int8, out b int8, inout c text, out d text) language plpgsql as $$
        begin
          select users.id, users.name into b, d from users where users.id = a;
          c := c || d || $2 || $4;
        end $$",
    );
    body.assert_valid();
    let references: Vec<_> = body
        .references()
        .into_iter()
        .map(|(_, names)| names)
        .collect();
    assert_eq!(references, [vec!["$a"], vec!["$c", "$d", "$b", "$d"]]);
}

#[test]
fn case_compares_a_variable() {
    Body::new(
        "create function f(kind text) returns int language plpgsql as $$
        begin
          case kind when 'a', 'b' then return 1; else return 2; end case;
        end $$",
    )
    .assert_valid();
}

#[test]
fn trigger_functions_may_read_transition_tables() {
    Body::new(
        "create function tg() returns trigger language plpgsql as $$
        begin
          perform count(*) from new_table join users on users.id = new_table.id;
          return null;
        end $$",
    )
    .assert_valid();
    assert_eq!(
        Body::new(
            "create function f() returns void language plpgsql as $$
            begin
              perform count(*) from new_table;
            end $$",
        )
        .findings(),
        [FindingKind::UnknownRelation {
            schema: None,
            name: "new_table".into()
        }]
    );
}

#[test]
fn transition_tables_hide_relations() {
    Body::new(
        "create function tg() returns trigger language plpgsql as $$
        begin
          perform users.email from users;
          return null;
        end $$",
    )
    .assert_valid();
    assert_eq!(
        Body::new(
            "create function tg() returns trigger language plpgsql as $$
            begin
              perform email from public.users;
              update users set email = '';
              return null;
            end $$",
        )
        .findings(),
        [
            FindingKind::UnknownColumn {
                relation: None,
                column: "email".into()
            },
            FindingKind::UnknownColumn {
                relation: Some("users".into()),
                column: "email".into()
            }
        ]
    );
}

#[test]
fn known_transition_tables_hide_only_their_names() {
    let sql = "create function tg() returns trigger language plpgsql as $$
        begin
          perform users.email from users;
          perform email from posts;
          perform count(*) from new_table;
          return null;
        end $$";
    let tables = [TransitionTable {
        name: "users".to_owned(),
        columns: None,
    }];
    let body = Body::new(sql).with_transition_tables(&tables);
    assert_eq!(
        body.findings(),
        [
            FindingKind::UnknownColumn {
                relation: None,
                column: "email".into()
            },
            FindingKind::UnknownRelation {
                schema: None,
                name: "new_table".into()
            }
        ]
    );
    // The transition table `users` is not the table: hover and go-to-definition find nothing.
    let relations: Vec<_> = body
        .resolve()
        .into_iter()
        .flat_map(|(_, resolution)| resolution.references)
        .filter_map(|reference| match reference {
            Reference::Relation { relation, .. } => Some(relation.name),
            _ => None,
        })
        .collect();
    assert_eq!(relations, ["posts"]);
    // Without the names of the transition tables, any name may be one.
    Body::new(sql).assert_valid();
}

#[test]
fn known_transition_tables_have_the_columns_of_their_table() {
    let sql = "create function tg() returns trigger language plpgsql as $$
        begin
          perform new_rows.a, b from new_rows;
          perform c from new_rows;
          perform r.c from new_rows as r (x);
          return null;
        end $$";
    // The columns of the table as the trigger sees it, like a table created after the function,
    // which the catalog of the function doesn't have.
    let search_path = vec!["public".to_owned()];
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse("create table events (a int, b text);")
        .expect("valid setup")
        .stmts()
    {
        crate::apply_resolved(&mut catalog, stmt, &search_path);
    }
    let columns = catalog
        .relation(Some("public"), "events", &search_path)
        .found()
        .and_then(|relation| relation.columns);
    assert!(columns.is_some());
    let tables = [TransitionTable {
        name: "new_rows".to_owned(),
        columns,
    }];
    assert_eq!(
        Body::new(sql).with_transition_tables(&tables).findings(),
        [
            FindingKind::UnknownColumn {
                relation: None,
                column: "c".into()
            },
            FindingKind::UnknownColumn {
                relation: Some("r".into()),
                column: "c".into()
            }
        ]
    );
    // Without the table of its triggers, its columns aren't known.
    let tables = [TransitionTable {
        name: "new_rows".to_owned(),
        columns: None,
    }];
    Body::new(sql)
        .with_transition_tables(&tables)
        .assert_valid();
}

#[test]
fn labels_qualify_variables() {
    let body = Body::new(
        "create function f(p int8) returns int8 language plpgsql as $$
        <<top>>
        declare n int8;
        begin
          <<nested>>
          declare n text;
          begin
            perform top.n, nested.n, f.p, f.found;
          end;
          -- `RETURN` of a variable alone has no expression.
          return top.n + 1;
        end $$",
    );
    body.assert_valid();
    let references: Vec<_> = body
        .references()
        .into_iter()
        .map(|(_, names)| names)
        .collect();
    assert_eq!(
        references,
        [
            vec![
                "n".to_owned(),
                "n".to_owned(),
                "$p".to_owned(),
                "found".to_owned()
            ],
            vec!["n".to_owned()]
        ]
    );
}

#[test]
fn loop_labels_qualify_loop_variables() {
    // The label of an integer `FOR` names the block of its variable, like that of a block
    // ([`opt_loop_label`]).
    //
    // [`opt_loop_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2460
    let body = Body::new(
        "create function f() returns int8 language plpgsql as $$
        <<top>>
        declare total int8 := 0;
        begin
          <<lbl>>
          for i in 1..3 loop
            total := top.total + lbl.i;
          end loop;
          -- `RETURN` of a variable alone has no expression.
          return total;
        end $$",
    );
    body.assert_valid();
    let references: Vec<_> = body
        .references()
        .into_iter()
        .map(|(_, names)| names)
        .collect();
    assert_eq!(
        references,
        [
            vec![],
            vec![],
            vec![],
            vec!["total".to_owned(), "i".to_owned()]
        ]
    );
}

#[test]
fn aliases_name_their_target() {
    let body = Body::new(
        "create function f(a int8, p int8) returns int8 language plpgsql as $$
        declare
          x alias for $1;
          \"Y\" alias for x;
          n int;
          q alias for f.p;
        begin
          declare m alias for n; begin perform m; end;
          perform x, \"Y\", q;
          return (select x from users where id = x);
        end $$",
    );
    body.assert_valid();
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(
        body.references(),
        [
            ("SELECT m".to_owned(), names(&["n"])),
            ("SELECT x, \"Y\", q".to_owned(), names(&["$a", "$a", "$p"])),
            (
                "SELECT (select x from users where id = x)".to_owned(),
                names(&["$a", "$a"])
            ),
        ]
    );
    assert_eq!(
        body.output_types()[..2],
        [vec![int4()], vec![int8(), int8(), int8()]]
    );
}

#[test]
fn label_paths_name_variables_and_fields() {
    let body = Body::after(
        "create table items (id int8, label text);",
        "create function f(p items) returns void language plpgsql as $$
        <<top>>
        declare
          it items;
          n int;
          a alias for it;
          pa alias for p;
          b alias for top.it.label;
        begin
          declare it int; begin
            perform top.n, top.it.id, top.a.label, f.p.id, pa.id, p.id, b.id;
            perform top.it.nope, top.a.nope, f.p.nope, pa.nope, p.nope;
          end;
        end $$",
    );
    let unknown = |relation: &str| FindingKind::UnknownColumn {
        relation: Some(relation.to_owned()),
        column: "nope".to_owned(),
    };
    assert_eq!(
        body.findings(),
        [
            unknown("it"),
            unknown("a"),
            unknown("p"),
            unknown("pa"),
            unknown("p")
        ]
    );
    assert_eq!(
        body.output_types()[0],
        [int4(), int8(), text(), int8(), int8(), int8(), int8()]
    );
    let names =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| (*name).to_owned()).collect() };
    assert_eq!(
        body.references()[0].1,
        names(&[
            "n", "it", "it.id", "it", "it.label", "$p", "p.id", "$p", "p.id", "$p", "p.id", "it",
            "it.id"
        ])
    );
}

#[test]
fn aliases_are_names_of_their_block() {
    let body = Body::new(
        "create function f() returns void language plpgsql as $$
        declare
          x int;
          a int8;
        begin
          declare a alias for x; begin perform a; end;
          perform a;
        end $$",
    );
    assert_eq!(body.output_types(), [vec![int4()], vec![int8()]]);
}

#[test]
fn variables_have_their_types() {
    let body = Body::new(
        "create function f(a int8) returns void language plpgsql as $$
        declare
          n int := a;
          r record;
          v users.name%type;
        begin
          perform n, a, r, v, found;
        end $$",
    );
    let bool_ = Some(Type::Named(pgls_catalog::typing::TypeId::Snapshot(16)));
    assert_eq!(
        body.output_types(),
        [vec![int8()], vec![int4(), int8(), None, None, bool_]]
    );
}

#[test]
fn inner_variables_shadow_outer_ones() {
    let body = Body::new(
        "create function f() returns void language plpgsql as $$
        declare x int8;
        begin
          declare x int; begin perform x; end;
          perform x;
        end $$",
    );
    assert_eq!(body.output_types(), [vec![int4()], vec![int8()]]);
}

/// The declarations of a body, each with the variable it shadows, as `name@line` and the
/// shadowed variable's line.
#[test]
fn declarations_know_the_variables_they_shadow() {
    let sql = "create function f(a int) returns void language plpgsql as $$
declare x int; found int; c cursor (x int, y int) for select x, y; y int;
begin
  declare x int; a int; begin
    for x in 1..2 loop null; end loop;
  end;
  declare d cursor (x int) for select x; x int; begin null; end;
exception when others then
  declare sqlerrm text; begin null; end;
end $$";
    let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let body = PlpgsqlBody::of(&stmt, sql).unwrap();
    let scopes = PlpgsqlNames::of(&stmt, &body, &[], &[]).unwrap();
    let declarations: Vec<_> = scopes
        .names
        .declared_variables()
        .into_iter()
        .map(|(declared, shadowed)| {
            (
                format!("{}@{}", declared.name, declared.lineno),
                shadowed.map(|shadowed| match shadowed {
                    PlpgsqlShadowed::Variable(shadowed) => shadowed.lineno,
                    PlpgsqlShadowed::Alias(_) => -1,
                }),
            )
        })
        .collect();
    assert_eq!(
        declarations,
        [
            // `found` shadows the variable that PL/pgSQL declares, on no line. The parameter `a`
            // is no variable.
            ("x@2".to_string(), None),
            ("found@2".to_string(), Some(0)),
            ("c@2".to_string(), None),
            ("y@2".to_string(), None),
            ("x@4".to_string(), Some(2)),
            ("a@4".to_string(), None),
            ("x@5".to_string(), Some(4)),
            ("d@7".to_string(), None),
            ("x@7".to_string(), Some(2)),
            // `SQLERRM` of the exception handler, declared on the line of `EXCEPTION`.
            ("sqlerrm@9".to_string(), Some(8)),
            // The argument of the cursor shadows the variable of the cursor's block declared
            // before it, not the one declared after it.
            ("x@2".to_string(), Some(2)),
            ("y@2".to_string(), None),
            // Its block declares the name only later, so it shadows the variable around it.
            ("x@7".to_string(), Some(2)),
        ]
    );
}

#[test]
fn visible_variables_are_those_in_scope() {
    let body = Body::new(
        "create function f(a int8) returns void language plpgsql as $$
        declare
          x int8 := a;
          y text;
        begin
          declare x int4; z bool; begin perform x; end;
          for i in 1..x loop perform i; end loop;
          case y when 'a' then perform y; end case;
          perform z;
        exception when others then
          raise notice '%', sqlerrm;
        end $$",
    );
    let found = || "found bool".to_owned();
    assert_eq!(
        body.visible_variables(),
        [
            // A default sees the variables declared before it.
            ("SELECT a".to_owned(), vec![found()]),
            // The inner `x` hides the outer one, innermost block first.
            (
                "SELECT x".to_owned(),
                vec!["x int4".into(), "z bool".into(), "y text".into(), found()]
            ),
            (
                "SELECT 1".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            (
                "SELECT x".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            (
                "SELECT i".to_owned(),
                vec!["i int4".into(), "x int8".into(), "y text".into(), found()]
            ),
            // Not the variable that the `CASE` compares its values with.
            (
                "SELECT y".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            (
                "SELECT \"__Case__Variable_7__\" IN ('a')".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            (
                "SELECT y".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            // `z` is out of scope.
            (
                "SELECT z".to_owned(),
                vec!["x int8".into(), "y text".into(), found()]
            ),
            (
                "SELECT sqlerrm".to_owned(),
                vec![
                    "sqlstate text".into(),
                    "sqlerrm text".into(),
                    "x int8".into(),
                    "y text".into(),
                    found()
                ]
            ),
        ]
    );
}

#[test]
fn defaults_only_see_earlier_declarations() {
    // `id` in the default of `a` is not the variable declared after it.
    assert_eq!(
        Body::new(
            "create function f() returns void language plpgsql as $$
            declare
              a int8 := (select max(id) from users);
              id int8;
            begin
            end $$",
        )
        .findings(),
        []
    );
}

#[test]
fn unknown_columns_are_reported() {
    assert_eq!(
        Body::new(
            "create function f(p int8) returns void language plpgsql as $$
            declare r record;
            begin
              perform nope from users where users.id = p;
              perform r.nope, f.nope;
              perform missing.x;
            end $$",
        )
        .findings(),
        [
            FindingKind::UnknownColumn {
                relation: None,
                column: "nope".into()
            },
            // The function's label has its parameters, and none is named `nope`.
            FindingKind::MissingFromClauseEntry { name: "f".into() },
            FindingKind::MissingFromClauseEntry {
                name: "missing".into()
            },
        ]
    );
}

#[test]
fn variables_that_are_also_columns_conflict() {
    let function = |pragma: &str| {
        format!(
            "create function f(id int8) returns table (name text) language plpgsql as $$
            {pragma}
            begin
              return query select users.name from users where users.id = id;
              update posts set title = 'x' where user_id = id returning title;
            end $$"
        )
    };
    assert_eq!(
        Body::new(&function("")).findings(),
        [conflict("id", "users"), conflict("id", "posts")]
    );
    assert_eq!(
        Body::new(&function("#variable_conflict use_column")).findings(),
        []
    );
    assert_eq!(
        Body::new(&function("#variable_conflict use_variable")).findings(),
        []
    );
    let conflicts = [conflict("id", "users"), conflict("id", "posts")];
    // Without the option, the database's `plpgsql.variable_conflict` setting decides, `error`
    // when the snapshot didn't read it.
    for (setting, reported) in [
        (None, true),
        (Some("error"), true),
        (Some("use_column"), false),
        (Some("use_variable"), false),
        (Some("USE_COLUMN"), false),
        (Some("invalid"), true),
    ] {
        let expected = if reported { &conflicts[..] } else { &[] };
        assert_eq!(
            Body::new(&function(""))
                .with_variable_conflict_setting(setting)
                .findings(),
            expected,
            "{setting:?}"
        );
        // The option wins over the setting, after other options and comments too.
        assert_eq!(
            Body::new(&function(
                "-- options\n#print_strict_params on\n/* x */ #Variable_Conflict error"
            ))
            .with_variable_conflict_setting(setting)
            .findings(),
            conflicts,
            "{setting:?}"
        );
        assert_eq!(
            Body::new(&function("#variable_conflict use_column"))
                .with_variable_conflict_setting(setting)
                .findings(),
            [],
            "{setting:?}"
        );
    }
    // Without a database, the setting has its default.
    assert_eq!(
        Body::after(
            "create table users (id int8, name text);
            create table posts (id int8, title text, user_id int8);",
            &function(""),
        )
        .without_database()
        .findings(),
        conflicts
    );
    // `RETURNS TABLE` columns are variables too.
    assert_eq!(
        Body::new(
            "create function f() returns table (id int8) language plpgsql as $$
            begin
              return query insert into users (id) values (1) returning id;
            end $$",
        )
        .findings(),
        [conflict("id", "users")]
    );
}

#[test]
fn variables_out_of_scope_dont_conflict() {
    Body::new(
        "create function f() returns void language plpgsql as $$
        begin
          declare name text; begin name := 'x'; end;
          for id in 1..3 loop end loop;
          perform name, id from users;
        exception when others then
          perform name from users;
        end $$",
    )
    .assert_valid();
    // Nor do they in statements that Postgres runs without PL/pgSQL's hooks.
    Body::new(
        "create function f(id int8) returns void language plpgsql as $$
        begin
          create view v as select id from users;
        end $$",
    )
    .assert_valid();
}

#[test]
fn do_blocks() {
    Body::new(
        "do $$
        declare n int8;
        begin
          select count(*) into n from users;
          raise notice '% %', n, inline_code_block.found;
        end $$",
    )
    .assert_valid();
    // The label of the block around the body has `FOUND`, not the variables of the body.
    assert_eq!(
        Body::new(
            "do $$
            declare n int8;
            begin
              raise notice '%', inline_code_block.n;
            end $$",
        )
        .findings(),
        [FindingKind::MissingFromClauseEntry {
            name: "inline_code_block".into()
        }]
    );
}

#[test]
fn sql_functions_dont_change() {
    // Columns take precedence over parameters.
    let stmt = pgls_query::parse("create function f(id int8) returns int8 language sql as ''")
        .unwrap()
        .into_root()
        .unwrap();
    let NodeEnum::CreateFunctionStmt(create) = &stmt else {
        unreachable!()
    };
    let function = FunctionContext::from_create_function(create).unwrap();
    assert!(function.plpgsql.is_none());
    let catalog = Catalog::from_base(database());
    let sql = "select name from users where id = id";
    let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let resolution = resolve(ResolveParams {
        stmt: &stmt,
        catalog: &catalog,
        search_path: &["public".to_owned()],
        function: Some(&function),
        transition_tables: None,
        sql: Some(sql),
        collect_references: false,
        collect_lookups: false,
    });
    assert_eq!(resolution.findings, []);
}

#[test]
fn records_and_rows_from_the_file() {
    Body::after(
        "create table items (id int8, label text); create type pair as (a int, b int);",
        "create function f(p pair) returns int language plpgsql as $$
        declare it items;
        begin
          select * into it from items where items.id = 1;
          return p.a + it.id;
        end $$",
    )
    .assert_valid();
}

#[test]
fn fields_of_row_variables_are_checked() {
    let body = Body::after(
        "create table items (id int8, label text); create type pair as (a int, b int);",
        "create function f() returns void language plpgsql as $$
        declare
          it items;
          u items%rowtype;
          q public.pair;
          r record;
        begin
          perform it.id, it.ctid, u.label, q.a, r.anything;
          perform it.nope, u.nope, q.c;
        end $$",
    );
    let unknown = |relation: &str, column: &str| FindingKind::UnknownColumn {
        relation: Some(relation.to_owned()),
        column: column.to_owned(),
    };
    assert_eq!(
        body.findings(),
        [
            unknown("it", "nope"),
            unknown("u", "nope"),
            unknown("q", "c")
        ]
    );
}

#[test]
fn fields_of_row_variables_reference_them() {
    let body = Body::after(
        "create table items (id int8, label text);",
        "create function f() returns void language plpgsql as $$
        declare
          it items;
          r record;
        begin
          perform it.id, r.anything;
        end $$",
    );
    assert_eq!(
        body.references(),
        [(
            "SELECT it.id, r.anything".to_owned(),
            vec![
                "it".to_owned(),
                "it.id".to_owned(),
                "r".to_owned(),
                "r.anything".to_owned()
            ]
        )]
    );
}

/// The field of `record.field` references the field, whether the record is a variable, also
/// qualified with its label, or a composite parameter. A field that a composite parameter of
/// known type doesn't have may be a function, and a scalar variable has no fields.
#[test]
fn fields_of_records_reference_them() {
    let body = Body::after(
        "create table items (id int8, label text); create type pair as (a int, b int);",
        "create function f(p pair, n int) returns void language plpgsql as $$
        <<blk>>
        declare
          it items;
          r record;
        begin
          perform blk.it.label, p.a, f.p.b, r.\"Mixed\", n.x;
        end $$",
    )
    .with_type_kinds();
    assert_eq!(
        body.references()[0].1,
        ["it", "it.label", "$p", "p.a", "$p", "p.b", "r", "r.Mixed"]
    );
}

#[test]
fn fields_of_row_variables_have_their_types() {
    let body = Body::after(
        "create table items (id int8, label text); create type pair as (a int, b int);",
        "create function f() returns void language plpgsql as $$
        declare
          it items;
          u items%rowtype;
          q pair;
          r record;
        begin
          perform it.id, u.id, q.a, r.id, it.nope;
        end $$",
    );
    assert_eq!(
        body.output_types(),
        [vec![int8(), int8(), int4(), None, None]]
    );
}

#[test]
fn fields_of_type_copies_and_domains_are_those_of_the_composite() {
    let body = Body::after(
        "create table items (id int8, label text); create domain item_row as items;",
        "create function f(p items, n int) returns void language plpgsql as $$
        declare
          it items;
          a alias for it;
          c1 it%type;
          c2 c1%type;
          c3 a%type;
          c4 p%type;
          c5 n%type;
          d item_row;
        begin
          declare it record; c6 it%type; begin perform c6.nope; end;
          perform c1.id, c2.id, c3.label, c4.id, d.id, d.ctid;
          perform c1.nope, c2.nope, c3.nope, c4.nope, d.nope;
        end $$",
    );
    let unknown = |relation: &str| FindingKind::UnknownColumn {
        relation: Some(relation.to_owned()),
        column: "nope".to_owned(),
    };
    assert_eq!(
        body.findings(),
        [
            unknown("c1"),
            unknown("c2"),
            unknown("c3"),
            unknown("c4"),
            unknown("d")
        ]
    );
    assert_eq!(
        body.output_types()[1],
        [int8(), int8(), text(), int8(), int8(), None]
    );
}

#[test]
fn fields_of_domain_parameters_are_checked() {
    Body::after(
        "create table items (id int8, label text); create domain item_row as items;",
        "create function f(p item_row) returns int8 language plpgsql as $$
        begin
          return p.id;
        end $$",
    )
    .assert_valid();
    let body = Body::after(
        "create table items (id int8, label text); create domain item_row as items;",
        "create function f(p item_row) returns int8 language plpgsql as $$
        begin
          return p.nope;
        end $$",
    );
    assert_eq!(
        body.findings(),
        [FindingKind::UnknownColumn {
            relation: Some("p".to_owned()),
            column: "nope".to_owned(),
        }]
    );
}

#[test]
fn qualified_type_copies_name_variables_and_parameters() {
    let body = Body::after(
        "create table items (id int8, label text);",
        "create function f(p items) returns void language plpgsql as $$
        <<top>>
        declare
          it items;
        begin
          declare it int; c1 top.it%type; c2 f.p%type; c3 c1%type; begin
            perform c1.id, c2.label, c3.id;
            perform c1.nope, c2.nope, c3.nope;
          end;
        end $$",
    );
    let unknown = |relation: &str| FindingKind::UnknownColumn {
        relation: Some(relation.to_owned()),
        column: "nope".to_owned(),
    };
    assert_eq!(
        body.findings(),
        [unknown("c1"), unknown("c2"), unknown("c3")]
    );
    assert_eq!(body.output_types()[0], [int8(), text(), int8()]);
}

#[test]
fn type_copies_of_rows_have_their_row_type() {
    let setup = "create table items (id int8, label text);";
    let sql = "create function f(p items) returns void language plpgsql as $$
        <<top>>
        declare
          it items;
          c1 it%type;
          c2 top.it%type;
          c3 p%type;
          c4 c1%type;
          r record;
          c5 r%type;
        begin
        end $$";
    let search_path = vec!["public".to_owned()];
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse(setup).expect("valid setup").stmts() {
        crate::apply_resolved(&mut catalog, stmt, &search_path);
    }
    let items = catalog
        .type_(Some("public"), "items", &search_path)
        .found()
        .and_then(|info| info.id.clone())
        .map(Type::Named);
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let body = PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
    let function = body.function().expect("a valid PL/pgSQL function");
    let locations = body.locate(function);
    let scopes = PlpgsqlNames::of(&stmt, &body, &locations.variables, &[]).expect("the names");
    let types = FunctionContext::plpgsql_datum_types(
        &stmt,
        function,
        &locations.variables,
        Some(&scopes.names),
        &catalog,
        &search_path,
    );
    let of = |name: &str| {
        let variable = scopes
            .names
            .variables
            .iter()
            .find(|variable| variable.name == name)
            .expect("the variable");
        types.get(variable.dno).cloned().flatten()
    };
    assert!(items.is_some());
    for name in ["it", "c1", "c2", "c3", "c4"] {
        assert_eq!(of(name), items, "{name}");
    }
    assert_eq!(of("c5"), None);
}

#[test]
fn rowtypes_have_the_row_type_of_their_relation() {
    let setup = "create table items (id int8, label text);";
    // libpg_query compiles a variable whose fields the body assigns as a record, and keeps the
    // others scalars of unknown type, which have no type.
    let sql = "create function f() returns void language plpgsql as $$
        declare
          a items%rowtype;
          b public.items % ROWTYPE;
          c items%rowtype;
          d missing%rowtype;
        begin
          a.id := 1;
          b.label := 'b';
          d.id := 1;
        end $$";
    let search_path = vec!["public".to_owned()];
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse(setup).expect("valid setup").stmts() {
        crate::apply_resolved(&mut catalog, stmt, &search_path);
    }
    let items = catalog
        .type_(Some("public"), "items", &search_path)
        .found()
        .and_then(|info| info.id.clone())
        .map(Type::Named);
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let body = PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
    let function = body.function().expect("a valid PL/pgSQL function");
    let locations = body.locate(function);
    let scopes = PlpgsqlNames::of(&stmt, &body, &locations.variables, &[]).expect("the names");
    let types = FunctionContext::plpgsql_datum_types(
        &stmt,
        function,
        &locations.variables,
        Some(&scopes.names),
        &catalog,
        &search_path,
    );
    let of = |name: &str| {
        let variable = scopes
            .names
            .variables
            .iter()
            .find(|variable| variable.name == name)
            .expect("the variable");
        types.get(variable.dno).cloned().flatten()
    };
    assert!(items.is_some());
    assert_eq!(of("a"), items);
    assert_eq!(of("b"), items);
    assert_eq!(of("c"), None);
    assert_eq!(of("d"), None);
}

#[test]
fn scalar_qualifiers_are_missing_from_clause_entries() {
    let body = Body::after(
        "create table items (id int8, label text); create domain pos as int;",
        "create function f(p int, q items) returns void language plpgsql as $$
        <<top>>
        declare
          n int;
          r record;
          d pos;
          e citext;
          u not_a_type;
          a alias for n;
        begin
          perform n.x, p.x, a.x, d.x, e.x;
          perform top.x, f.x;
          perform top.n, f.p, r.x, u.x;
          perform n.id from items n;
          perform n.x from (select 1 as n) s;
          declare r int; q int; begin perform r.x, q.id; end;
          declare r pos; q citext; begin perform r.x, q.id; end;
        end $$",
    )
    .with_type_kinds();
    let missing = |name: &str| FindingKind::MissingFromClauseEntry {
        name: name.to_owned(),
    };
    assert_eq!(
        body.findings(),
        [
            missing("n"),
            missing("p"),
            missing("a"),
            missing("d"),
            missing("e"),
            missing("top"),
            missing("f"),
        ]
    );
}

#[test]
fn declarations_know_the_aliases_they_shadow() {
    let sql = "create function f() returns void language plpgsql as $$
declare x int; a alias for x;
begin
  declare a int; b int; begin null; end;
end $$";
    let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let body = PlpgsqlBody::of(&stmt, sql).unwrap();
    let function = body.function().unwrap();
    let locations = body.locate(function);
    let scopes = PlpgsqlNames::of(&stmt, &body, &locations.variables, &[]).unwrap();
    let declarations: Vec<_> = scopes
        .names
        .declared_variables()
        .into_iter()
        .filter(|(declared, _)| declared.lineno > 0)
        .map(|(declared, shadowed)| {
            let shadowed = shadowed.map(|shadowed| match shadowed {
                PlpgsqlShadowed::Variable(variable) => format!("variable {}", variable.name),
                PlpgsqlShadowed::Alias(alias) => format!("alias {}", alias.name),
            });
            (declared.name.clone(), shadowed)
        })
        .collect();
    assert_eq!(
        declarations,
        [
            ("x".to_owned(), None),
            ("a".to_owned(), Some("alias a".to_owned())),
            ("b".to_owned(), None),
        ]
    );
}

/// The types of `new.id, old.id, new.nope` in a trigger function whose `NEW` and `OLD` are
/// `row`, resolved against `catalog`, with the findings.
fn trigger_row_fields(
    row: Arc<TypeInfo>,
    catalog: &Catalog,
    search_path: &[String],
) -> Vec<(Vec<Option<Type>>, Vec<FindingKind>)> {
    let sql = "create function tg() returns trigger language plpgsql as $$
        begin
          perform new.id, old.id, new.nope;
          return new;
        end $$";
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    Expression::all(&stmt, sql)
        .into_iter()
        .map(|mut expr| {
            expr.function = expr.function.with_trigger_row(row.clone());
            let resolution = expr
                .resolve(catalog, search_path, None)
                .expect("a resolution");
            let columns = resolution
                .output
                .and_then(|output| output.columns())
                .unwrap_or_default();
            let types: Vec<_> = columns.into_iter().map(|column| column.ty).collect();
            let findings: Vec<_> = resolution
                .findings
                .into_iter()
                .map(|finding| finding.kind)
                .collect();
            (types, findings)
        })
        .collect()
}

#[test]
fn fields_of_trigger_rows_have_the_types_of_the_table() {
    let search_path = vec!["public".to_owned()];
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse("create table orders (id int8, total numeric);")
        .expect("valid setup")
        .stmts()
    {
        crate::apply_resolved(&mut catalog, stmt, &search_path);
    }
    let row = catalog
        .type_(Some("public"), "orders", &search_path)
        .found()
        .expect("the row type of orders");
    assert_eq!(
        trigger_row_fields(row, &catalog, &search_path),
        [(
            vec![int8(), int8(), None],
            vec![FindingKind::UnknownColumn {
                relation: Some("new".to_owned()),
                column: "nope".to_owned(),
            }]
        )]
    );
}

#[test]
fn fields_of_trigger_rows_of_tables_the_catalog_doesnt_have_have_their_columns() {
    let search_path = vec!["public".to_owned()];
    let catalog = Catalog::from_base(database());
    let Some(NodeEnum::CreateStmt(create)) =
        pgls_query::parse("create table orders (id int8, total numeric);")
            .expect("valid sql")
            .into_root()
    else {
        panic!("a CREATE TABLE");
    };
    let row = catalog
        .created_table(&create, &search_path)
        .expect("the table it creates")
        .row_type();
    assert_eq!(row.id, None);
    assert_eq!(
        trigger_row_fields(Arc::new(row), &catalog, &search_path),
        [(
            vec![int8(), int8(), None],
            vec![FindingKind::UnknownColumn {
                relation: Some("new".to_owned()),
                column: "nope".to_owned(),
            }]
        )]
    );
}

#[test]
fn dynamic_parameters_of_trigger_rows_have_the_types_of_the_table() {
    let search_path = vec!["public".to_owned()];
    let mut catalog = Catalog::from_base(database());
    for stmt in pgls_query::parse("create table orders (id int8, total numeric);")
        .expect("valid setup")
        .stmts()
    {
        crate::apply_resolved(&mut catalog, stmt, &search_path);
    }
    let row = catalog
        .type_(Some("public"), "orders", &search_path)
        .found()
        .expect("the row type of orders");
    let sql = "create function tg() returns trigger language plpgsql as $$
        begin
          execute 'select $1' using new.id;
          return new;
        end $$";
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let body = PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
    let (dynamic, function) = FunctionContext::plpgsql_statements(&stmt, &body)
        .into_iter()
        .find(|(statement, _)| statement.kind == EmbeddedKind::PlpgsqlDynamicStatement)
        .expect("the dynamic SQL");
    let function = function.expect("its context");
    let root = pgls_query::parse(&dynamic.sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let types = |function: &FunctionContext| -> Vec<Option<Type>> {
        resolve(ResolveParams {
            stmt: &root,
            catalog: &catalog,
            search_path: &search_path,
            function: Some(function),
            transition_tables: None,
            sql: None,
            collect_references: false,
            collect_lookups: false,
        })
        .output
        .and_then(|output| output.columns())
        .unwrap_or_default()
        .into_iter()
        .map(|column| column.ty)
        .collect()
    };
    assert_eq!(types(&function.with_trigger_row(row)), [int8()]);
    // Without the table of the triggers, `new.id` has no type.
    assert_eq!(types(&function), [None]);
}

/// Counts of what the expressions of the PL/pgSQL functions in the regression suite reference.
#[derive(Default)]
struct Counts {
    functions: usize,
    expressions: usize,
    /// Expressions whose SQL doesn't parse, like those of functions with syntax errors that
    /// Postgres only reports when they run.
    unparsable: usize,
    parameters: usize,
    /// Variables of a type in `pg_catalog`.
    typed_variables: usize,
    /// Variables whose type isn't certain.
    opaque_variables: usize,
}

/// Resolves every expression of every PL/pgSQL function and `DO` block that Postgres accepted
/// in its regression suite, against the catalog after the statements before it. A finding is a
/// false positive.
///
/// Functions are checked against the catalog right after their `CREATE FUNCTION`, with the
/// statements of their body applied in order, so expressions that reference an object created
/// later, or that test errors when they run, are reported. They are listed in
/// [`RUNTIME_ERRORS`].
#[test]
fn reports_nothing_postgres_accepts() {
    let search_path = vec!["public".to_owned()];
    let mut snapshot = String::new();
    let mut false_positives = Vec::new();
    let mut runtime_errors = vec![0; RUNTIME_ERRORS.len()];
    let mut elapsed = std::time::Duration::ZERO;
    let mut functions = 0;
    for version in pgls_postgres_regress::versions() {
        let base: Snapshot = serde_json::from_str(&version.catalog_json()).expect("the catalog");
        let base = Arc::new(CatalogBase::new(Arc::new(base)));
        let mut counts = Counts::default();
        for file in version.files() {
            let mut catalog = Catalog::from_base(base.clone());
            for statement in &file.statements {
                if statement.verdict != Verdict::Accepted {
                    continue;
                }
                let sql = file.sql(statement);
                let Some(root) = pgls_query::parse(sql).ok().and_then(|x| x.into_root()) else {
                    continue;
                };
                // The body runs after the function exists, and may call it.
                crate::apply_resolved(&mut catalog, &root, &search_path);
                let body = PlpgsqlBody::of(&root, sql).filter(|body| {
                    body.function()
                        .is_some_and(|function| function.action.is_some())
                });
                if let Some(body) = &body {
                    counts.functions += 1;
                    let started = Instant::now();
                    // The statements of the body change the catalog for those after them, like
                    // the `CREATE TEMP TABLE` before the `INSERT` into it.
                    let mut body_catalog = catalog.clone();
                    let resolved: Vec<_> = Expression::of(&root, body)
                        .into_iter()
                        .map(|expr| {
                            let resolution = expr.resolve(&body_catalog, &search_path, None);
                            expr.apply(&mut body_catalog, &search_path);
                            (expr, resolution)
                        })
                        .collect();
                    elapsed += started.elapsed();
                    for (expr, resolution) in resolved {
                        counts.expressions += 1;
                        let Some(resolution) = resolution else {
                            counts.unparsable += 1;
                            continue;
                        };
                        counts.count(&expr, &resolution);
                        for finding in resolution.findings {
                            match RUNTIME_ERRORS.iter().position(|(name, needle, _)| {
                                file.name == *name && expr.sql.contains(needle)
                            }) {
                                Some(index) => runtime_errors[index] += 1,
                                None => false_positives.push(format!(
                                    "{}/{}: {:?}\n  {}",
                                    version.major, file.name, finding.kind, expr.sql
                                )),
                            }
                        }
                    }
                }
            }
        }
        functions += counts.functions;
        writeln!(snapshot, "{}: {}", version.tag, counts.summary()).unwrap();
    }
    // The scopes of a function's expressions, and their parsing and resolution.
    eprintln!(
        "{functions} functions in {elapsed:?}, {:?} per function",
        elapsed / u32::try_from(functions.max(1)).unwrap_or(u32::MAX)
    );
    insta::assert_snapshot!(snapshot);
    assert!(
        false_positives.is_empty(),
        "{} findings in PL/pgSQL functions Postgres accepted:\n\n{}",
        false_positives.len(),
        false_positives.join("\n\n")
    );
    let unused: Vec<_> = RUNTIME_ERRORS
        .iter()
        .zip(runtime_errors)
        .filter(|(_, count)| *count == 0)
        .map(|((file, needle, _), _)| format!("{file} `{needle}`"))
        .collect();
    assert!(unused.is_empty(), "entries that match nothing: {unused:?}");
}

/// Expressions of functions that Postgres accepted, but that fail when they run against the
/// catalog of the `CREATE FUNCTION`: the file, a snippet of the expression, and why.
const RUNTIME_ERRORS: &[(&str, &str, &str)] = &[
    (
        "conversion",
        "test_enc_conversion(",
        "created with the psql variable `:'regresslib'`, so the statement doesn't parse",
    ),
    (
        "encoding",
        "test_text_to_wchars(",
        "created with the psql variable `:'regresslib'`, so the statement doesn't parse",
    ),
    (
        "encoding",
        "test_wchars_to_text(",
        "created with the psql variable `:'regresslib'`, so the statement doesn't parse",
    ),
    (
        "plpgsql",
        "tg_hub_adjustslots(",
        "the trigger function is created before the function it calls",
    ),
    (
        "plpgsql",
        "tg_backlink_",
        "the trigger function is created before the function it calls",
    ),
    (
        "plpgsql",
        "tg_slotlink_",
        "the trigger function is created before the function it calls",
    ),
    (
        "plpgsql",
        "tenk1",
        "created by test_setup, not by this file",
    ),
    (
        "plpgsql",
        "SELECT sqlstate",
        "`excpt_test1` and `excpt_test2` test that SQLSTATE is only in exception handlers",
    ),
    (
        "plpgsql",
        "SELECT sqlerrm",
        "`excpt_test1` and `excpt_test2` test that SQLERRM is only in exception handlers",
    ),
    (
        "triggers",
        "main_table",
        "`ALTER TABLE main_table DROP COLUMN b` is rolled back, but the test applies every \
         accepted statement",
    ),
    (
        "returning",
        "RETURNING new.f1, new.f4",
        "`joinview_upd_trig_fn` tests that RETURNING new.f1 in a trigger function is ambiguous \
         between NEW and RETURNING's new: its trigger fails with 42702",
    ),
    (
        "truncate",
        "truncprim",
        "the function is created before the tables it fills",
    ),
    (
        "truncate",
        "truncpart",
        "the function is created before the tables it fills",
    ),
];

impl Counts {
    fn count(&mut self, expr: &Expression, resolution: &Resolution) {
        for reference in &resolution.references {
            match reference {
                Reference::Parameter { .. } => self.parameters += 1,
                Reference::Variable { index, .. } => {
                    let typed = expr
                        .function
                        .plpgsql
                        .as_ref()
                        .and_then(|scope| scope.names.variables.get(*index))
                        .is_some_and(|variable| variable.type_name.is_some());
                    if typed {
                        self.typed_variables += 1;
                    } else {
                        self.opaque_variables += 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn summary(&self) -> String {
        format!(
            "{} functions, {} expressions ({} unparsable), references to {} parameters, {} typed \
             and {} opaque variables",
            self.functions,
            self.expressions,
            self.unparsable,
            self.parameters,
            self.typed_variables,
            self.opaque_variables
        )
    }
}

/// The names that statements name without an expression for them reference the parameter or
/// variable that PL/pgSQL keeps: the variable that an alias names, and the record of a field. A
/// qualified name references its label too.
#[test]
fn targets_of_statements_reference_their_datums() {
    let sql = "create function f(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  r record;
  t alias for total;
begin
  n := 1;
  blk.total := n;
  t := 2;
  for r in select 1 as f loop
    r.f := 1;
  end loop;
  get diagnostics total = row_count;
  return total;
end $$";
    assert_eq!(
        targets(sql),
        [
            ("t", "total".to_owned()),
            ("total", "total".to_owned()),
            ("n", "$n".to_owned()),
            ("blk.total", "total".to_owned()),
            ("blk", "label blk".to_owned()),
            ("t", "total".to_owned()),
            ("r", "r".to_owned()),
            ("r", "r".to_owned()),
            ("f", "field f of r".to_owned()),
            ("total", "total".to_owned()),
            ("total", "total".to_owned()),
        ]
    );
}

/// The field of a target, like `f` of `r.f := ...` and `blk.r."F" := ...`, references the field
/// of the record, also in an `INTO` list, and of a composite parameter.
#[test]
fn fields_of_targets_reference_them() {
    let sql = r#"create function f(p pair) returns void language plpgsql as $$
<<blk>>
declare
  r record;
begin
  r.f := 1;
  blk.r."F" := 2;
  p.a := 3;
  select 1, 2 into r.f, p.b;
end $$"#;
    assert_eq!(
        targets(sql),
        [
            ("r", "r".to_owned()),
            ("f", "field f of r".to_owned()),
            ("blk.r", "r".to_owned()),
            ("blk", "label blk".to_owned()),
            ("\"F\"", "field F of r".to_owned()),
            ("p", "$p".to_owned()),
            ("a", "field a of p".to_owned()),
            ("r", "r".to_owned()),
            ("f", "field f of r".to_owned()),
            ("p", "$p".to_owned()),
            ("b", "field b of p".to_owned()),
        ]
    );
}

#[test]
fn cursors_of_statements_reference_their_variables() {
    let sql = "create function f(rc refcursor) returns void language plpgsql as $$
<<blk>>
declare
  c cursor (p int) for select p;
  x int;
begin
  open c(1);
  fetch next from blk.c into x;
  move c;
  close c;
  open rc for select 1;
  for r in c(2) loop end loop;
end $$";
    assert_eq!(
        targets(sql),
        [
            ("c", "c".to_owned()),
            ("blk.c", "c".to_owned()),
            ("blk", "label blk".to_owned()),
            ("x", "x".to_owned()),
            ("c", "c".to_owned()),
            ("c", "c".to_owned()),
            ("rc", "$rc".to_owned()),
            ("c", "c".to_owned()),
        ]
    );
}

/// An alias and its target reference what the target names where the alias is declared, if
/// that is certain: for `r.f` the record, which PL/pgSQL takes for it, and the field its field. A
/// qualified target references its label too, also the function's name.
#[test]
fn alias_declarations_reference_their_targets() {
    let sql = "create function f(n int, m int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  r record;
  a alias for $1;
  b alias for f.m;
  t alias for blk.total;
  u alias for t;
  g alias for r.f;
begin
  declare
    total int;
    o alias for blk.total;
  begin
  end;
  return total;
end $$";
    assert_eq!(
        targets(sql),
        [
            ("a", "$n".to_owned()),
            ("$1", "$n".to_owned()),
            ("b", "$m".to_owned()),
            ("f.m", "$m".to_owned()),
            ("f", "label f".to_owned()),
            ("t", "total".to_owned()),
            ("blk.total", "total".to_owned()),
            ("blk", "label blk".to_owned()),
            ("u", "total".to_owned()),
            ("t", "total".to_owned()),
            ("g", "r".to_owned()),
            ("r", "r".to_owned()),
            ("f", "field f of r".to_owned()),
            ("o", "total".to_owned()),
            ("blk.total", "total".to_owned()),
            ("blk", "label blk".to_owned()),
            ("total", "total".to_owned()),
        ]
    );
}

/// The function's name qualifies a target as the label of its block, the named arguments of
/// `OPEN` and of a loop over a cursor reference the cursor's parameters, `x%TYPE` references `x`
/// and the label of `label.x%TYPE`, and the alias of `r.f` and its target reference the record,
/// which PL/pgSQL takes for it, and the field its field.
#[test]
fn function_labels_cursor_arguments_type_copies_and_aliases_of_fields_are_targets() {
    let sql = "create function named(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  c cursor (p int, q int) for select p + q;
  copy blk.total%type;
  other total%type;
  r record;
  a alias for r.f;
begin
  named.n := 1;
  open c(q := 1, p => 2);
  for item in c(1, /* q */ q := 2) loop end loop;
  return 1;
end $$";
    assert_eq!(
        targets(sql),
        [
            ("blk.total", "total".to_owned()),
            ("blk", "label blk".to_owned()),
            ("total", "total".to_owned()),
            ("a", "r".to_owned()),
            ("r", "r".to_owned()),
            ("f", "field f of r".to_owned()),
            ("named.n", "$n".to_owned()),
            ("named", "label named".to_owned()),
            ("c", "c".to_owned()),
            ("q", "q".to_owned()),
            ("p", "p".to_owned()),
            ("c", "c".to_owned()),
            ("q", "q".to_owned()),
        ]
    );
}

/// The text of each of [`PlpgsqlNames::targets`] of the function that `sql` creates, with the
/// name of what it references.
fn targets(sql: &str) -> Vec<(&str, String)> {
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let body = PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
    let function = FunctionContext::plpgsql_statements(&stmt, &body)
        .into_iter()
        .find_map(|(_, function)| function)
        .expect("a context");
    let names = &function.plpgsql.as_ref().expect("PL/pgSQL names").names;
    names
        .targets()
        .iter()
        .map(|target| {
            let name = match target {
                Reference::Parameter { index, .. } => {
                    format!("${}", function.params[*index].name.as_deref().unwrap())
                }
                Reference::Variable { index, .. } => names.variables[*index].name.clone(),
                Reference::Label { index, .. } => format!("label {}", names.labels[*index].name),
                Reference::Field { record, name, .. } => {
                    format!(
                        "field {name} of {}",
                        datum_name(&function, *record).unwrap()
                    )
                }
                other => format!("{other:?}"),
            };
            let span = target.span().expect("a span");
            (&sql[std::ops::Range::<usize>::from(span)], name)
        })
        .collect()
}

/// Each labelled block and loop has a label of its own, even with the name of another one.
/// `<<label>>` declares it, and `EXIT`, `CONTINUE`, `END` and the qualifier of a target name it,
/// like the qualifier of a variable in an expression. The function's own label, its name, is
/// declared in its signature.
#[test]
fn labels_are_named_by_their_statements_and_expressions() {
    let sql = "create function f(n int) returns int language plpgsql as $$
<<top>>
declare
  total int := 0;
begin
  <<scan>>
  for i in 1..n loop
    continue scan when i = 2;
    top.total := top.total + f.n;
    declare
      total int := 1;
    begin
      exit scan when top.total > total;
    end;
  end loop scan;
  <<scan>>
  loop
    exit scan;
  end loop;
  return total;
end top $$";
    let stmt = pgls_query::parse(sql)
        .expect("valid sql")
        .into_root()
        .expect("one statement");
    let body = PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
    let contexts = FunctionContext::plpgsql_statements(&stmt, &body);
    let function = contexts
        .iter()
        .find_map(|(_, function)| function.as_ref())
        .expect("a context");
    let names = &function.plpgsql.as_ref().expect("PL/pgSQL names").names;
    let line = |span: TextRange| sql[..usize::from(span.start())].matches('\n').count();
    let labels: Vec<_> = names
        .labels
        .iter()
        .map(|label| {
            let declaration = label.declaration.expect("a declaration");
            (label.name.as_str(), label.kind, line(declaration))
        })
        .collect();
    assert_eq!(
        labels,
        [
            ("f", PlpgsqlLabelKind::Function, 0),
            ("top", PlpgsqlLabelKind::Block, 1),
            ("scan", PlpgsqlLabelKind::Loop, 5),
            ("scan", PlpgsqlLabelKind::Loop, 15)
        ]
    );

    // The declarations and the names that statements name, by line.
    let named = |references: &mut dyn Iterator<Item = Reference>| -> Vec<(usize, String)> {
        references
            .filter_map(|reference| match reference {
                Reference::Label { span, index, .. } => {
                    let span = span.expect("a span");
                    assert_eq!(&sql[span], names.labels[index].name);
                    Some((line(span), format!("label {index}")))
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        named(&mut names.declarations()),
        [
            (1, "label 1".to_owned()),
            (5, "label 2".to_owned()),
            (15, "label 3".to_owned())
        ]
    );
    assert_eq!(
        named(&mut names.targets().iter().cloned()),
        [
            (7, "label 2".to_owned()),
            (8, "label 1".to_owned()),
            (12, "label 2".to_owned()),
            (14, "label 2".to_owned()),
            (17, "label 3".to_owned()),
            (20, "label 1".to_owned())
        ]
    );

    // In expressions, past the variable of the inner block that shadows `top.total`. `f.n` is
    // qualified with the function's name, the label of its own block.
    let catalog = Catalog::without_database();
    let expressions: Vec<_> = contexts
        .iter()
        .filter_map(|(statement, function)| {
            let stmt = pgls_query::parse(&statement.sql).ok()?.into_root()?;
            let resolution = resolve(ResolveParams {
                stmt: &stmt,
                catalog: &catalog,
                search_path: &[],
                function: function.as_ref(),
                transition_tables: None,
                sql: Some(&statement.sql),
                collect_references: true,
                collect_lookups: false,
            });
            let labels: Vec<_> = resolution
                .references
                .iter()
                .filter_map(|reference| match reference {
                    Reference::Label { span, index, .. } => {
                        Some((&statement.sql[span.expect("a span")], *index))
                    }
                    _ => None,
                })
                .collect();
            (!labels.is_empty()).then_some(labels)
        })
        .collect();
    assert_eq!(expressions, [vec![("top", 1), ("f", 0)], vec![("top", 1)]]);
}
