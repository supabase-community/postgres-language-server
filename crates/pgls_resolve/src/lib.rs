//! Conservative name resolution of a single statement against a [`Catalog`].
//!
//! The resolver reports a [`Finding`] only when Postgres would certainly raise the error. Whenever
//! something is not known with certainty (an unknown object, a relation whose columns are not
//! known, a construct the resolver doesn't model), it stays silent.
//!
//! Not modelled yet, so never reported: the columns of scalar functions in `FROM`, `NATURAL`
//! joins of items whose columns are not known, `XMLTABLE`/`JSON_TABLE` and `TABLESAMPLE`, the
//! `ORDER BY` of set operations, recursive CTEs, and statements with psql identifier parameters
//! (`:schema.table`).

mod column_name;
#[cfg(test)]
mod differential_tests;
pub(crate) mod expr;
mod lookups;
pub use lookups::{LookupKind, OperatorConstruct, SearchPathLookup};
#[cfg(test)]
mod lookup_tests;
mod nodes;
pub use nodes::create_function_stmt::{DeclaredResult, ResultShape};
mod output;
pub use output::{QueryOutput, Star, TargetOutput};
mod plpgsql;
pub use plpgsql::{
    DynamicParam, PlpgsqlAlias, PlpgsqlLabel, PlpgsqlLabelKind, PlpgsqlNames, PlpgsqlScope,
    PlpgsqlScopes, PlpgsqlShadowed, PlpgsqlSymbol, PlpgsqlVariable, PlpgsqlVariableKind,
    VariableConflict,
};
#[cfg(test)]
mod plpgsql_tests;
mod plpgsql_usage;
pub use plpgsql_usage::{PlpgsqlDefaultFieldRead, PlpgsqlFieldRead, PlpgsqlUsage};
#[cfg(test)]
mod reference_tests;
mod resolver;
mod roles_and_schemas;
mod scope;
mod span;
pub use span::Tokens;
mod star;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod type_tests;
mod utils;
mod volatility;
pub use volatility::contains_volatile_functions;

use std::sync::Arc;

use pgls_catalog::typing::{Type, TypedColumn, lookup_rowtype_domain, resolve_unknown_outputs};
use pgls_catalog::{Catalog, ColumnInfo, Lookup, TypeInfo, TypeKind};
use pgls_query::{NodeEnum, protobuf};
use pgls_text_size::TextRange;
use resolver::Resolver;

/// A parameter of the function whose body is being resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionParam {
    pub name: Option<String>,
    pub type_schema: Option<String>,
    pub type_name: String,
    pub is_array: bool,
    /// How the function passes the parameter, like `OUT`. `FuncParamDefault` for a parameter
    /// without a mode, which is an `IN` parameter.
    pub mode: protobuf::FunctionParameterMode,
}

impl FunctionParam {
    /// The type as the parser read it, like `int4` or `public.status[]`, with the schema
    /// unless it is `pg_catalog`.
    pub fn type_label(&self) -> String {
        let mut label = match self.type_schema.as_deref() {
            Some(schema) if schema != "pg_catalog" => format!("{schema}.{}", self.type_name),
            _ => self.type_name.clone(),
        };
        if self.is_array {
            label.push_str("[]");
        }
        label
    }

    /// The type of the parameter in the body of its function. Postgres parses the body when the
    /// function is called, with polymorphic parameters (`anyelement`, `anyarray`, ...) resolved
    /// to the types of the call's arguments ([`prepare_sql_fn_parse_info`]), so their type in
    /// the body is unknown. Other pseudo-types are not allowed for parameters of SQL functions
    /// ([`fmgr_sql_validator`]).
    ///
    /// [`prepare_sql_fn_parse_info`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L286
    /// [`fmgr_sql_validator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L873
    pub fn type_in(&self, catalog: &Catalog, search_path: &[String]) -> Option<Type> {
        let Lookup::Found(info) =
            catalog.type_(self.type_schema.as_deref(), &self.type_name, search_path)
        else {
            return None;
        };
        if info.kind == Some(TypeKind::Pseudo) {
            return None;
        }
        if self.is_array {
            let element = info.id.as_ref()?;
            let Lookup::Found(array) = catalog.type_by_id(element) else {
                return None;
            };
            return array.array.clone().map(Type::Named);
        }
        info.id.clone().map(Type::Named)
    }

    /// The parameter's type if it isn't an array, or the base type of a domain, see
    /// [`lookup_rowtype_domain`], whose fields are its attributes if it is a composite type.
    ///
    /// Cost: a type lookup, and one per domain.
    pub(crate) fn row_type(&self, catalog: &Catalog, search_path: &[String]) -> Option<TypeInfo> {
        if self.is_array {
            return None;
        }
        let info = catalog
            .type_(self.type_schema.as_deref(), &self.type_name, search_path)
            .found()?;
        lookup_rowtype_domain(catalog, info).map(Arc::unwrap_or_clone)
    }
}

/// The function whose body is being resolved. Its parameters are in scope, and in a PL/pgSQL
/// function its variables, see [`FunctionContext::plpgsql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionContext {
    pub function_name: String,
    pub params: Vec<FunctionParam>,
    /// The names in scope at an expression of a PL/pgSQL function, `None` in a SQL function.
    pub plpgsql: Option<PlpgsqlScope>,
    /// The volatility that the function declares, `VOLATILE` if it declares none. `None` for a
    /// procedure and a `DO` block, which have none.
    pub volatility: Option<pgls_catalog::Behavior>,
}

/// A transition table of the triggers that run a PL/pgSQL trigger function, like `new_table` in
/// `REFERENCING NEW TABLE AS new_table`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionTable {
    pub name: String,
    /// The columns of the table of the triggers that name it, as they see it. `None` if they
    /// are on different tables, or the table or its columns aren't certain.
    pub columns: Option<Vec<ColumnInfo>>,
}

pub struct ResolveParams<'a> {
    pub stmt: &'a NodeEnum,
    pub catalog: &'a Catalog,
    /// The explicit search path of the session.
    pub search_path: &'a [String],
    /// Set when the statement is in the body of a SQL or PL/pgSQL function.
    pub function: Option<&'a FunctionContext>,
    /// The transition tables of the triggers that run the PL/pgSQL trigger function of
    /// `function`. `None` if they aren't known, so that any name may be one.
    pub transition_tables: Option<&'a [TransitionTable]>,
    /// The statement text, used to compute the spans of findings and references.
    pub sql: Option<&'a str>,
    /// Whether to collect the [`Resolution::references`].
    pub collect_references: bool,
    /// Whether to collect the [`Resolution::lookups`].
    pub collect_lookups: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingKind {
    UnknownRelation {
        schema: Option<String>,
        name: String,
    },
    UnknownColumn {
        relation: Option<String>,
        column: String,
    },
    UnknownSchema {
        name: String,
    },
    AmbiguousColumn {
        column: String,
        candidates: Vec<String>,
    },
    OperatorMismatch {
        operator: String,
        left: Option<pgls_catalog::typing::Type>,
        right: pgls_catalog::typing::Type,
        failure: MatchFailure,
    },
    FunctionArgumentMismatch {
        schema: Option<String>,
        name: String,
        args: Vec<pgls_catalog::typing::Type>,
        failure: MatchFailure,
        /// Whether `CALL` calls it, which only calls procedures.
        procedure: bool,
    },
    /// `CALL` of a function, aggregate or window function: the arguments select one that isn't
    /// a procedure.
    NotAProcedure {
        schema: Option<String>,
        name: String,
        args: Vec<pgls_catalog::typing::Type>,
    },
    InvalidCast {
        from: pgls_catalog::typing::Type,
        to: pgls_catalog::typing::Type,
    },
    AssignmentMismatch {
        column: String,
        column_type: pgls_catalog::typing::Type,
        expr_type: pgls_catalog::typing::Type,
    },
    UnknownFunction {
        schema: Option<String>,
        name: String,
        arg_count: usize,
        /// Whether functions with this name exist, but none accepts `arg_count` arguments.
        name_exists: bool,
    },
    InsertColumnMismatch {
        expected: usize,
        found: usize,
    },
    /// A value other than `DEFAULT` is assigned to a generated column or to a
    /// `GENERATED ALWAYS` identity column.
    GeneratedColumnAssignment {
        column: String,
        /// Whether INSERT assigns it, rather than UPDATE or `ON CONFLICT DO UPDATE`.
        insert: bool,
        /// Whether the column is an identity column, rather than a generated column.
        identity: bool,
    },
    UnknownType {
        schema: Option<String>,
        name: String,
    },
    MissingFromClauseEntry {
        name: String,
    },
    /// A MERGE, or `merge_action()`, that Postgres rejects while parsing it.
    InvalidMerge(MergeError),
    /// An `INTO` on a select of a set operation other than the left-most one.
    IntoNotOnFirstSelect,
    /// An unqualified name in a PL/pgSQL function is both a variable and a column, under
    /// `#variable_conflict error`, or the `plpgsql.variable_conflict` setting `error`, its
    /// default. Postgres raises `42702 ambiguous_column`
    /// ([`plpgsql_post_column_ref`]).
    ///
    /// [`plpgsql_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1183
    VariableConflict {
        name: String,
        /// The relations with a column of this name.
        relations: Vec<String>,
    },
    /// The final statement of a SQL function doesn't return what the function is declared to
    /// return.
    FunctionReturnMismatch {
        /// The declared result type, e.g. `users`, `int4`, or `record`.
        declared: String,
        mismatch: ReturnMismatch,
    },
}

/// What makes a MERGE invalid, from [`transformMergeStmt`] and [`transformMergeSupportFunc`].
/// Postgres raises `42601 syntax_error` for all of them but `DuplicateName`, which raises
/// `42712 duplicate_alias`.
///
/// [`transformMergeStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_merge.c#L107
/// [`transformMergeSupportFunc`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1388
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeError {
    /// `WITH RECURSIVE` before MERGE.
    RecursiveWith,
    /// A `WHEN` clause after a `WHEN` clause of the same kind without condition, which matches
    /// every row first.
    UnreachableWhen,
    /// The target and the source have the same name.
    DuplicateName { name: String },
    /// `merge_action()` outside the RETURNING list of MERGE.
    MergeActionOutsideReturning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchFailure {
    NoMatch,
    Ambiguous,
}

/// How the final statement of a SQL function differs from the declared result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnMismatch {
    /// It returns `found` columns instead of `expected`.
    ColumnCount { expected: usize, found: usize },
    /// It is not a query, so it returns no rows.
    NoRows,
    /// A column can't be assigned to its declared type. `position` is the 1-based column
    /// of a composite result, `None` for a scalar result.
    ColumnType {
        position: Option<usize>,
        expected: pgls_catalog::typing::Type,
        found: pgls_catalog::typing::Type,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    /// The span relative to the start of the statement, if known.
    pub span: Option<TextRange>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolution {
    pub findings: Vec<Finding>,
    /// The names that resolve to exactly one object, in the order the resolver visits them.
    /// Empty unless [`ResolveParams::collect_references`] is set.
    pub references: Vec<Reference>,
    /// The names that Postgres looks up through the search path, whether or not their objects
    /// exist, ordered by location. Empty unless [`ResolveParams::collect_lookups`] is set.
    pub lookups: Vec<SearchPathLookup>,
    /// The output of the statement's top-level query: of a SELECT, also with `INTO`, of the
    /// query of `CREATE VIEW` or `CREATE TABLE AS`, or of the RETURNING list of INSERT, UPDATE,
    /// DELETE or MERGE. `None` for other statements. The entries have their
    /// [`TargetOutput::span`] if the statement creates a relation from the output (a view,
    /// `CREATE TABLE AS` or `SELECT INTO`) and its text is known.
    pub output: Option<QueryOutput>,
}

/// A name in the statement that resolves to exactly one object. Names that match no object or
/// several, or whose object can't be determined with certainty, have no reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// A function call.
    Function {
        /// The location of the function name in the statement.
        location: i32,
        /// The span of the (possibly qualified) function name.
        span: Option<TextRange>,
        /// Shared with the catalog.
        function: std::sync::Arc<pgls_catalog::FunctionInfo>,
        /// The parameter that each argument of the call is passed to, in the order of the call's
        /// arguments. Expanded variadic arguments all go to the variadic parameter.
        arguments: Vec<ResolvedCallArgument>,
    },
    /// An operator, like `+` in `a + b` or `=` in `a IN (b, c)`, at the location of its
    /// expression. Where an expression applies several operators, like `>=` and `<=` for
    /// `BETWEEN`, only the first one has a reference, and the `=` that `CASE x WHEN y` compares
    /// with has none.
    Operator {
        /// The location of the operator expression in the statement.
        location: i32,
        /// The span of the operator.
        span: Option<TextRange>,
        operator: pgls_catalog::OperatorInfo,
    },
    /// A column reference, like `name`, `u.name`, or `public.users.name`.
    Column {
        /// The location of the column reference in the statement.
        location: i32,
        /// The span of the whole column reference, including its qualifiers.
        span: Option<TextRange>,
        source: ColumnSource,
        /// The column as its source defines it: under its own name, even if an alias renames it
        /// (`users u(user_id)`). Columns of CTEs and subqueries have their inferred type.
        column: pgls_catalog::ColumnInfo,
    },
    /// A relation of the catalog, in FROM, or the target of INSERT, UPDATE, DELETE, or COPY.
    /// CTEs referenced by name are not relations of the catalog, and have no reference.
    Relation {
        /// The location of the relation name in the statement.
        location: i32,
        /// The span of the (possibly qualified) relation name, without its alias.
        span: Option<TextRange>,
        relation: pgls_catalog::RelationInfo,
    },
    /// The type of a cast, like `int` in `x::int` or `date` in `date 'today'`, or a type in DDL,
    /// like a column type in `CREATE TABLE` or a parameter type in `CREATE FUNCTION`.
    Type {
        /// The location of the type name in the statement.
        location: i32,
        /// The span of the (possibly qualified) type name, with every word of multi-word types
        /// like `double precision`, and without modifiers like `(10)` or `[]`. The precision of
        /// `timestamp(3) with time zone` is inside the span.
        span: Option<TextRange>,
        type_info: pgls_catalog::TypeInfo,
    },
    /// A parameter of the SQL function whose body is resolved, by name (`id`, `fn.id`) or by
    /// number (`$1`).
    Parameter {
        /// The location of the parameter reference in the statement.
        location: i32,
        /// The span of the whole parameter reference, including the function name qualifier.
        span: Option<TextRange>,
        /// The index of the parameter in [`FunctionContext::params`].
        index: usize,
    },
    /// A variable of the PL/pgSQL function whose body is resolved, by name (`total`) or
    /// qualified by the label of its block (`outer.total`).
    Variable {
        /// The location of the variable reference in the statement.
        location: i32,
        /// The span of the whole variable reference, including the label.
        span: Option<TextRange>,
        /// The index of the variable in [`PlpgsqlNames::variables`].
        index: usize,
    },
    /// A field of a record of the function whose body is resolved, like `price` of `r.price`
    /// and of `outer.r.price`: of a PL/pgSQL variable that PL/pgSQL reads as a record, or of a
    /// composite parameter. Where the statements of the body name it, like `r.price := ...`, see
    /// [`PlpgsqlNames::targets`]. Its column, if the record's row type is known, see
    /// [`FunctionContext::plpgsql_field`].
    Field {
        /// The location of the field's name in the statement, or of the qualified name if the
        /// statement's text isn't known.
        location: i32,
        /// The span of the field's name.
        span: Option<TextRange>,
        /// The record, by its `dno`: the parameters are the first datums, see
        /// [`PlpgsqlSymbol::Datum`].
        record: usize,
        /// The field's name.
        name: String,
    },
    /// The label of a block or loop of the PL/pgSQL function whose body is resolved, as the
    /// qualifier of a variable, like `outer` of `outer.total`. Where the statements of the body
    /// name it, like `<<outer>>` and `EXIT outer`, see [`PlpgsqlNames::declarations`] and
    /// [`PlpgsqlNames::targets`].
    Label {
        /// The location of the name in the statement.
        location: i32,
        /// The span of the label.
        span: Option<TextRange>,
        /// The index of the label in [`PlpgsqlNames::labels`].
        index: usize,
    },
    /// A string literal that is coerced to an enum type, like `'happy'` in `mood = 'happy'`, or
    /// to an array of it, like `'{happy,sad}'` in `mood = any('{happy,sad}')`. Only recorded
    /// where the enum type is certain: casts, operators whose other operand is the enum,
    /// function parameters of the enum type or of a polymorphic type that the other arguments
    /// resolve to it, the values of `CASE`, `COALESCE`, `GREATEST`, `LEAST` and the columns of
    /// `VALUES` whose common type is the enum, and values assigned to enum columns in INSERT
    /// (also from a plain SELECT) and UPDATE.
    EnumLiteral {
        /// The location of the literal in the statement.
        location: i32,
        /// The span of the literal, including its quotes.
        span: Option<TextRange>,
        type_info: pgls_catalog::TypeInfo,
    },
    /// The name of a common table expression, where the WITH clause defines it and where FROM
    /// references it.
    Cte {
        /// The location of the name in the statement.
        location: i32,
        /// The span of the name.
        span: Option<TextRange>,
        name: String,
    },
    /// A schema named on its own rather than as the qualifier of a name, like `app` in
    /// `create schema app`, `grant usage on schema app to reader`, or `set search_path to app`.
    Schema {
        /// The location of the name in the statement.
        location: i32,
        /// The span of the name.
        span: Option<TextRange>,
        name: String,
    },
    /// A role of the database, like `reader` in `grant select on t to reader`.
    Role {
        /// The location of the name in the statement.
        location: i32,
        /// The span of the name.
        span: Option<TextRange>,
        name: String,
    },
    /// The alias of a table or CTE in FROM, of the target of INSERT, UPDATE, or DELETE, or of
    /// `old` or `new` in RETURNING, where it is defined, like `u` in `from users as u` and `o` in
    /// `returning with (old as o)`. References to it, like `u` in `u.name`, are part of their
    /// column reference.
    Alias {
        /// The location of the alias in the statement.
        location: i32,
        /// The span of the alias.
        span: Option<TextRange>,
        name: String,
    },
    /// A `*`, `t.*` or `s.t.*` in a select list or RETURNING list whose columns are all known.
    Star {
        /// The location of the `*`, or of the qualifier of `t.*`.
        location: i32,
        /// The span of the `*`, including its qualifier.
        span: Option<TextRange>,
        /// The columns that the `*` expands to, in order.
        columns: Vec<StarColumn>,
    },
}

/// A column that a `*` expands to, and the name that references it from where the `*` is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarColumn {
    /// The qualifier of the column, e.g. `["u"]` for `u.name`. Empty if the column name alone
    /// references it. `None` if no name references it with certainty: another column of its
    /// FROM item has its name, or the item has no name, or another item has the item's name.
    pub qualifier: Option<Vec<String>>,
    pub name: String,
}

impl Reference {
    pub fn location(&self) -> i32 {
        match self {
            Self::Function { location, .. }
            | Self::Operator { location, .. }
            | Self::Column { location, .. }
            | Self::Relation { location, .. }
            | Self::Type { location, .. }
            | Self::Parameter { location, .. }
            | Self::Variable { location, .. }
            | Self::Field { location, .. }
            | Self::Label { location, .. }
            | Self::EnumLiteral { location, .. }
            | Self::Cte { location, .. }
            | Self::Alias { location, .. }
            | Self::Schema { location, .. }
            | Self::Role { location, .. }
            | Self::Star { location, .. } => *location,
        }
    }

    pub fn span(&self) -> Option<TextRange> {
        match self {
            Self::Function { span, .. }
            | Self::Operator { span, .. }
            | Self::Column { span, .. }
            | Self::Relation { span, .. }
            | Self::Type { span, .. }
            | Self::Parameter { span, .. }
            | Self::Variable { span, .. }
            | Self::Field { span, .. }
            | Self::Label { span, .. }
            | Self::EnumLiteral { span, .. }
            | Self::Cte { span, .. }
            | Self::Alias { span, .. }
            | Self::Schema { span, .. }
            | Self::Role { span, .. }
            | Self::Star { span, .. } => *span,
        }
    }
}

/// Where a referenced column comes from. Only the FROM item that a column reference resolves to
/// is followed, not where the columns of a CTE or subquery come from in turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnSource {
    /// A table, view, or other relation of the catalog.
    Relation { schema: String, name: String },
    /// A common table expression, by its name rather than the alias that references it.
    Cte { name: String },
    /// A subquery in FROM, by its alias. `None` if it has none.
    Subquery { alias: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedCallArgument {
    /// The index of the parameter in the arguments of the function's signature.
    pub parameter: usize,
    /// Whether the argument is passed by name, as in `f(a => 1)`.
    pub named: bool,
}

/// Resolves the names of a statement.
pub fn resolve(params: ResolveParams<'_>) -> Resolution {
    let mut resolver = Resolver::new(
        params.catalog,
        params.search_path,
        params.function,
        params.sql,
    )
    .collecting(params.collect_references, params.collect_lookups)
    .with_transition_tables(params.transition_tables)
    .reporting_variable_conflicts(resolves_variables(params.stmt));
    let mut output = nodes::resolve_statement(&mut resolver, params.stmt);
    // Only the entries of a relation's columns need spans, and computing them scans the tokens
    // of the statement.
    if params.sql.is_some()
        && creates_relation(params.stmt)
        && let Some(output) = output.as_mut()
    {
        for target in &mut output.targets {
            target.span = resolver.target_span(target.entry_location);
        }
    }
    roles_and_schemas::record_roles_and_schemas(&mut resolver, params.stmt);

    resolver.into_resolution(output)
}

/// The output columns of `query`, like the query of a view, `CREATE TABLE AS` or `SELECT INTO`,
/// as the relation it creates has them: unknown literals become `text`. `None` if they are not
/// known with certainty. `function` is the SQL function whose body the query is in, whose
/// parameters are in scope.
pub fn query_columns(
    query: &protobuf::Node,
    catalog: &Catalog,
    search_path: &[String],
    function: Option<&FunctionContext>,
) -> Option<Vec<TypedColumn>> {
    let resolution = resolve(ResolveParams {
        stmt: query.node.as_ref()?,
        catalog,
        search_path,
        function,
        transition_tables: None,
        sql: None,
        collect_references: false,
        collect_lookups: false,
    });
    resolve_unknown_outputs(catalog, resolution.output?.columns())
}

/// Resolves `stmt` against `catalog` and applies it, with the output columns of its query, like
/// the walk does.
#[cfg(test)]
pub(crate) fn apply_resolved(
    catalog: &mut pgls_catalog::Catalog,
    stmt: &NodeEnum,
    search_path: &[String],
) {
    let output = resolve(ResolveParams {
        stmt,
        catalog,
        search_path,
        function: None,
        transition_tables: None,
        sql: None,
        collect_references: false,
        collect_lookups: false,
    })
    .output
    .and_then(|output| output.columns());
    catalog.apply(stmt, search_path, output.as_deref());
}

/// Whether `stmt` creates a relation with the output columns of its query: a view,
/// `CREATE TABLE AS` or `SELECT INTO`, whose `INTO` is on the left-most select of a set
/// operation.
fn creates_relation(stmt: &NodeEnum) -> bool {
    match stmt {
        NodeEnum::ViewStmt(_) | NodeEnum::CreateTableAsStmt(_) => true,
        NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_some(),
        _ => false,
    }
}

/// Whether PL/pgSQL resolves its variables in `stmt` when it parses it with its hooks, before it
/// runs. Utility statements such as `CREATE VIEW` are only parsed when they run, without the
/// hooks ([`transformStmt`]).
///
/// [`transformStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L355
fn resolves_variables(stmt: &NodeEnum) -> bool {
    matches!(
        stmt,
        NodeEnum::SelectStmt(_)
            | NodeEnum::InsertStmt(_)
            | NodeEnum::UpdateStmt(_)
            | NodeEnum::DeleteStmt(_)
            | NodeEnum::MergeStmt(_)
    )
}
