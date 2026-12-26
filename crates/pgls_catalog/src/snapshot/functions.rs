use pgls_query::protobuf::{CreateFunctionStmt, DefElem, Node};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use super::code::Code;
#[cfg(feature = "db")]
use super::{SnapshotItem, load::Rows};
use crate::FunctionArgumentMode;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ProcKind {
    #[default]
    Function,
    Aggregate,
    Window,
    Procedure,
    /// A `pg_proc.prokind` we don't know.
    #[serde(other)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    Unknown,
}

// `pg_proc.prokind`, a `"char"`.
impl From<i8> for ProcKind {
    fn from(code: i8) -> Self {
        match code.cast_unsigned() {
            b'f' => Self::Function,
            b'p' => Self::Procedure,
            b'w' => Self::Window,
            b'a' => Self::Aggregate,
            _ => Self::Unknown,
        }
    }
}

/// `Behavior` describes the characteristics of the function. Is it deterministic? Does it changed due to side effects, and if so, when?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Behavior {
    /// The function is a pure function (same input leads to same output.)
    Immutable,

    /// The results of the function do not change within a scan.
    Stable,

    /// The results of the function might change at any time.
    #[default]
    Volatile,
}

impl Behavior {
    /// The volatility that the options of `CREATE FUNCTION` or `ALTER FUNCTION` set, if any.
    pub fn of_options(options: &[Node]) -> Option<Self> {
        let def = DefElem::find(options, "volatility")?;
        match def.arg.as_deref().and_then(Node::string_value)? {
            "immutable" => Some(Self::Immutable),
            "stable" => Some(Self::Stable),
            "volatile" => Some(Self::Volatile),
            _ => None,
        }
    }

    /// The volatility of the function that `create` creates, after `later`, the actions of the
    /// `ALTER FUNCTION` statements after it: that of the last one that sets it, or `VOLATILE`,
    /// the default.
    pub fn of_function(create: &CreateFunctionStmt, later: &[&[Node]]) -> Self {
        later
            .iter()
            .rev()
            .chain([&create.options.as_slice()])
            .find_map(|options| Self::of_options(options))
            .unwrap_or(Self::Volatile)
    }

    /// The keyword of the volatility, like `IMMUTABLE`.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Immutable => "IMMUTABLE",
            Self::Stable => "STABLE",
            Self::Volatile => "VOLATILE",
        }
    }
}

impl From<Option<String>> for Behavior {
    // `functions.sql` gives no behavior for a `provolatile` it doesn't know. Like then, a
    // function is volatile unless it is known not to be.
    fn from(s: Option<String>) -> Self {
        match s.as_deref() {
            Some("IMMUTABLE") => Behavior::Immutable,
            Some("STABLE") => Behavior::Stable,
            _ => Behavior::Volatile,
        }
    }
}

/// The mode of a function argument, as `functions.sql` gives it for `pg_proc.proargmodes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentMode {
    In,
    Out,
    InOut,
    Variadic,
    /// A column of `RETURNS TABLE`.
    Table,
}

impl ArgumentMode {
    /// The mode in the catalog: the columns of `RETURNS TABLE` are output arguments.
    pub fn function_argument_mode(self) -> FunctionArgumentMode {
        match self {
            Self::In => FunctionArgumentMode::In,
            Self::Out | Self::Table => FunctionArgumentMode::Out,
            Self::InOut => FunctionArgumentMode::InOut,
            Self::Variadic => FunctionArgumentMode::Variadic,
        }
    }
}

impl From<FunctionArgumentMode> for ArgumentMode {
    fn from(mode: FunctionArgumentMode) -> Self {
        match mode {
            FunctionArgumentMode::In => Self::In,
            FunctionArgumentMode::Out => Self::Out,
            FunctionArgumentMode::InOut => Self::InOut,
            FunctionArgumentMode::Variadic => Self::Variadic,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FunctionArg {
    /// `in`, `out`, `inout`, `variadic` or `table`.
    pub mode: Code<ArgumentMode>,

    pub name: String,

    /// Refers to the argument type's ID in the `pg_type` table.
    pub type_id: i64,

    pub has_default: Option<bool>,
}

impl FunctionArg {
    /// The argument's mode in the catalog, `None` when the snapshot's mode is unknown.
    pub fn mode(&self) -> Option<FunctionArgumentMode> {
        self.mode.get().map(ArgumentMode::function_argument_mode)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FunctionArgs {
    pub args: Vec<FunctionArg>,
}

/// An argument as `functions.sql` sends it: mode, name, type ID and whether it has a default.
/// The order must be that of `jsonb_build_array` in the query. Swapping mode and name would not
/// fail: a mode we don't know is allowed.
type ArgRow = (Code<ArgumentMode>, String, i64, Option<bool>);

impl From<Option<JsonValue>> for FunctionArgs {
    // `functions.sql` builds the array, so it has this shape. Should it ever not, the function
    // has no arguments rather than the server panicking.
    fn from(s: Option<JsonValue>) -> Self {
        let rows = s
            .map(serde_json::from_value::<Vec<ArgRow>>)
            .transpose()
            .unwrap_or_else(|error| {
                tracing::error!("Unexpected function arguments in the snapshot: {error}");
                None
            })
            .unwrap_or_default();
        let args = rows
            .into_iter()
            .map(|(mode, name, type_id, has_default)| FunctionArg {
                mode,
                name,
                type_id,
                has_default,
            })
            .collect();
        FunctionArgs { args }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Function {
    /// The Id (`oid`).
    pub id: i64,

    /// Number of trailing input arguments with defaults.
    #[serde(default)]
    pub input_defaults: i16,

    /// Variadic argument element type oid, or zero when not variadic.
    #[serde(default)]
    pub variadic_type_id: i64,

    /// The name of the schema the function belongs to.
    pub schema: String,

    /// The name of the function.
    pub name: String,

    /// e.g. `plpgsql/sql` or `internal`.
    pub language: String,

    pub kind: ProcKind,

    /// The full definition of the function. Includes the full `CREATE OR REPLACE...` shenanigans. Not set for internal functions.
    pub definition: Option<String>,

    /// The Rust representation of the function's arguments.
    pub args: FunctionArgs,

    /// Comma-separated list of argument types, in the form required for a CREATE FUNCTION statement. For example, `"text, smallint"`. `None` if the function doesn't take any arguments.
    pub argument_types: Option<String>,

    /// Comma-separated list of argument types, in the form required to identify a function in an ALTER FUNCTION statement. For example, `"text, smallint"`. `None` if the function doesn't take any arguments.
    pub identity_argument_types: Option<String>,

    /// An ID identifying the return type. For example, `2275` refers to `cstring`. 2278 refers to `void`.
    pub return_type_id: Option<i64>,

    /// The return type, for example "text", "trigger", or "void".
    pub return_type: Option<String>,

    /// If the return type is a composite type, this will point the matching entry's `oid` column in the `pg_class` table. `None` if the function does not return a composite type.
    pub return_type_relation_id: Option<i64>,

    /// Does the function returns multiple values of a data type?
    pub is_set_returning_function: bool,

    /// See `Behavior`.
    pub behavior: Behavior,

    /// Is the function's security set to `Definer` (true) or `Invoker` (false)?
    pub security_definer: bool,
}

impl Function {
    /// The arguments a call passes: the input arguments, and for a procedure its output
    /// arguments too, which `CALL` passes (`FuncnameGetCandidates` with `include_out_arguments`):
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1272
    pub fn call_arguments(&self) -> impl Iterator<Item = &FunctionArg> {
        let is_procedure = self.kind == ProcKind::Procedure;
        self.args.args.iter().filter(move |arg| {
            arg.mode()
                .is_some_and(|mode| mode.is_call_argument(is_procedure))
        })
    }
}

#[cfg(feature = "db")]
impl SnapshotItem for Function {
    type Item = Function;

    async fn load(rows: &mut Rows<'_>) -> Result<Vec<Function>, sqlx::Error> {
        rows.fetch_all(sqlx::query_file_as!(
            Function,
            "src/snapshot/queries/functions.sql"
        ))
        .await
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use crate::snapshot::load::Rows;
    use sqlx::postgres::PgPoolOptions;
    use sqlx::{Executor, PgPool};

    use super::{ArgumentMode, Function, FunctionArgs};
    use crate::snapshot::{Behavior, Snapshot, SnapshotItem, functions::ProcKind};

    #[pgls_test_utils::db_test]
    async fn loads(pool: PgPool) {
        let setup = r#"
          create table coos (
            id serial primary key,
            name text
          );

          create or replace function my_cool_foo()
          returns trigger
          language plpgsql
          security invoker
          as $$
          begin
            raise exception 'dont matter';
          end;
          $$;

          create or replace procedure my_cool_proc()
          language plpgsql
          security invoker
          as $$
          begin
            raise exception 'dont matter';
          end;
          $$;

          create or replace function string_concat_state(
            state text, 
            value text, 
            separator text)
          returns text
          language plpgsql
          as $$
          begin
              if state is null then
                  return value;
              else
                  return state || separator || value;
              end if;
          end;
          $$;

          create aggregate string_concat(text, text) (
            sfunc = string_concat_state,
            stype = text,
            initcond = ''
          );
        "#;

        pool.execute(setup).await.unwrap();

        let cache = Snapshot::load(&pool).await.unwrap();

        // Find and check the function
        let foo_fn = cache
            .functions
            .iter()
            .find(|f| f.name == "my_cool_foo")
            .unwrap();
        assert_eq!(foo_fn.schema, "public");
        assert_eq!(foo_fn.kind, ProcKind::Function);
        assert_eq!(foo_fn.language, "plpgsql");
        assert_eq!(foo_fn.return_type.as_deref(), Some("trigger"));
        assert!(!foo_fn.security_definer);
        assert_eq!(foo_fn.behavior, Behavior::Volatile);

        // Find and check the procedure
        let proc_fn = cache
            .functions
            .iter()
            .find(|f| f.name == "my_cool_proc")
            .unwrap();

        assert_eq!(proc_fn.kind, ProcKind::Procedure);
        assert_eq!(proc_fn.language, "plpgsql");
        assert!(!proc_fn.security_definer);

        // Find and check the aggregate
        let agg_fn = cache
            .functions
            .iter()
            .find(|f| f.name == "string_concat")
            .unwrap();
        assert_eq!(agg_fn.kind, ProcKind::Aggregate);
        assert_eq!(agg_fn.language, "internal"); // Aggregates are often "internal"
        // The return type should be text
        assert_eq!(agg_fn.return_type.as_deref(), Some("text"));

        // Find and check the state function for the aggregate
        let state_fn = cache
            .functions
            .iter()
            .find(|f| f.name == "string_concat_state")
            .unwrap();

        assert_eq!(state_fn.kind, ProcKind::Function);
        assert_eq!(state_fn.language, "plpgsql");
        assert_eq!(state_fn.return_type.as_deref(), Some("text"));
        assert_eq!(state_fn.args.args.len(), 3);
        let arg_names: Vec<_> = state_fn.args.args.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(arg_names, &["state", "value", "separator"]);
    }

    /// A cost over `jit_above_cost`, 100,000 by default, makes Postgres compile the query on
    /// every load, which takes longer than running it.
    #[pgls_test_utils::db_test]
    async fn estimated_cost_stays_far_below_the_jit_threshold(pool: PgPool) {
        const TOTAL_COST_MAX: f64 = 20_000.0;

        let plan: serde_json::Value = sqlx::query_scalar(concat!(
            "explain (format json) ",
            include_str!("queries/functions.sql")
        ))
        .fetch_one(&pool)
        .await
        .unwrap();

        let cost = plan
            .pointer("/0/Plan/Total Cost")
            .and_then(serde_json::Value::as_f64)
            .unwrap();
        assert!(cost < TOTAL_COST_MAX, "estimated cost is {cost}");
    }

    #[pgls_test_utils::db_test]
    async fn arguments_keep_their_order_without_hash_aggregates(pool: PgPool) {
        pool.execute(
            "create function outbetween(
               a int, out o int, b int default 1, inout p int default 2, c int default 3
             ) language sql as 'select 1, 2';",
        )
        .await
        .unwrap();

        let options = pool
            .connect_options()
            .as_ref()
            .clone()
            .options([("enable_hashagg", "off")]);
        let sorting_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let functions = Function::load(&mut Rows::of(&mut sorting_pool.acquire().await.unwrap()))
            .await
            .unwrap();
        sorting_pool.close().await;

        let function = functions.iter().find(|f| f.name == "outbetween").unwrap();
        let names: Vec<_> = function.args.args.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["a", "o", "b", "p", "c"]);
    }

    #[pgls_test_utils::db_test]
    async fn arguments_have_all_fields(pool: PgPool) {
        use ArgumentMode::{In, InOut, Out, Table, Variadic};
        const INT4: i64 = 23;
        const TEXT: i64 = 25;
        const INT4_ARRAY: i64 = 1007;

        pool.execute(
            r#"
            create function all_in(a int, b text default 'x') returns int
              language sql as 'select 1';
            create function unnamed(int, text default 'x') returns int
              language sql as 'select 1';
            create function partly_named(int, b text) returns int
              language sql as 'select 1';
            create function with_outputs(a int, inout b text, out c int)
              language sql as $$ select 'x', 1 $$;
            create function with_variadic(a text, variadic rest int[]) returns int
              language sql as 'select 1';
            create function with_table(a int default 1) returns table (b text, c int)
              language sql as $$ select 'x', 1 $$;
            create function odd_names("in" int, "a ""b"", 'c' [d] {e} \ ü" text) returns int
              language sql as 'select 1';
            create function without_arguments() returns int language sql as 'select 1';
            "#,
        )
        .await
        .unwrap();

        let functions = Function::load(&mut Rows::of(&mut pool.acquire().await.unwrap()))
            .await
            .unwrap();
        let arguments = |name: &str| -> Vec<_> {
            let function = functions.iter().find(|f| f.name == name).unwrap();
            function
                .args
                .args
                .iter()
                .map(|a| {
                    (
                        a.mode.get().unwrap(),
                        a.name.as_str(),
                        a.type_id,
                        a.has_default,
                    )
                })
                .collect()
        };

        assert_eq!(
            arguments("all_in"),
            [(In, "a", INT4, Some(false)), (In, "b", TEXT, Some(true))]
        );
        assert_eq!(
            arguments("unnamed"),
            [(In, "", INT4, Some(false)), (In, "", TEXT, Some(true))]
        );
        assert_eq!(
            arguments("partly_named"),
            [(In, "", INT4, Some(false)), (In, "b", TEXT, Some(false))]
        );
        // `pg_proc` counts only the input arguments, so those after them have no `has_default`.
        assert_eq!(
            arguments("with_outputs"),
            [
                (In, "a", INT4, Some(false)),
                (InOut, "b", TEXT, Some(false)),
                (Out, "c", INT4, None)
            ]
        );
        assert_eq!(
            arguments("with_variadic"),
            [
                (In, "a", TEXT, Some(false)),
                (Variadic, "rest", INT4_ARRAY, Some(false))
            ]
        );
        assert_eq!(
            arguments("with_table"),
            [
                (In, "a", INT4, Some(true)),
                (Table, "b", TEXT, None),
                (Table, "c", INT4, None)
            ]
        );
        assert_eq!(
            arguments("odd_names"),
            [
                (In, "in", INT4, Some(false)),
                (In, r#"a "b", 'c' [d] {e} \ ü"#, TEXT, Some(false))
            ]
        );
        assert_eq!(arguments("without_arguments"), []);

        // No argument of a built-in function has a mode we don't know either.
        assert!(
            functions
                .iter()
                .flat_map(|f| &f.args.args)
                .all(|a| a.mode.get().is_some())
        );
    }

    #[pgls_test_utils::db_test]
    async fn exported_arguments_are_objects(pool: PgPool) {
        pool.execute(
            "create function exported(a int, out b text) language sql as $$ select 'x' $$;",
        )
        .await
        .unwrap();

        let snapshot = Snapshot::load(&pool).await.unwrap();
        let function = snapshot
            .functions
            .iter()
            .find(|f| f.name == "exported")
            .unwrap();

        assert_eq!(
            serde_json::to_value(function).unwrap()["args"],
            serde_json::json!({
                "args": [
                    { "mode": "in", "name": "a", "type_id": 23, "has_default": false },
                    { "mode": "out", "name": "b", "type_id": 25, "has_default": null },
                ]
            })
        );
    }

    #[test]
    fn arguments_of_another_shape_are_dropped() {
        for value in [
            serde_json::json!([["in", "a", 23]]),
            serde_json::json!([["in", "a", 23, false, 1]]),
            serde_json::json!([{ "mode": "in", "name": "a", "type_id": 23, "has_default": false }]),
        ] {
            assert!(FunctionArgs::from(Some(value)).args.is_empty());
        }
    }

    #[pgls_test_utils::db_test]
    async fn definition_contains_the_code(pool: PgPool) {
        pool.execute(
            r#"
            create function in_plpgsql() returns int language plpgsql as $$
            begin
              return 41 + 1;
            end;
            $$;

            create function in_begin_atomic(a int) returns int language sql
            begin atomic
              select a + 42;
            end;

            create function in_c(internal) returns internal language c
            as '$libdir/plpgsql', 'plpgsql_call_handler';

            create aggregate an_aggregate(int) (sfunc = int4pl, stype = int);
            "#,
        )
        .await
        .unwrap();

        let functions = Function::load(&mut Rows::of(&mut pool.acquire().await.unwrap()))
            .await
            .unwrap();
        let definition = |name: &str| {
            let function = functions.iter().find(|f| f.name == name).unwrap();
            function.definition.as_deref()
        };

        let plpgsql = definition("in_plpgsql").unwrap();
        assert!(plpgsql.contains("return 41 + 1;"), "{plpgsql}");
        let begin_atomic = definition("in_begin_atomic").unwrap();
        assert!(begin_atomic.contains("BEGIN ATOMIC"), "{begin_atomic}");
        assert!(begin_atomic.contains("(a + 42)"), "{begin_atomic}");
        let c = definition("in_c").unwrap();
        assert!(
            c.contains("AS '$libdir/plpgsql', $function$plpgsql_call_handler$function$"),
            "{c}"
        );
        assert_eq!(definition("an_aggregate"), None);
    }

    #[test]
    fn loads_a_schema_json_with_the_body() {
        let mut function = serde_json::to_value(Function {
            name: "greet".into(),
            definition: Some("create function greet() ...".into()),
            ..Default::default()
        })
        .unwrap();
        function["body"] = "select 1".into();
        let mut json = serde_json::to_value(Snapshot::default()).unwrap();
        json["typing_metadata"] = true.into();
        json["functions"] = serde_json::json!([function]);

        let snapshot = Snapshot::from_json(&json.to_string()).expect("Failed to load the JSON");

        assert_eq!(snapshot.functions.len(), 1);
        assert_eq!(snapshot.functions[0].name, "greet");
        assert_eq!(
            snapshot.functions[0].definition.as_deref(),
            Some("create function greet() ...")
        );
    }
}
