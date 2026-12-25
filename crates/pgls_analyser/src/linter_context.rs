use std::cell::{Cell, OnceCell};
use std::sync::Arc;

use pgls_analyse::{GroupCategory, RuleCategory, RuleGroup, RuleMetadata};
use pgls_catalog::typing::{Decision, Type, TypeId, type_is_rowtype};
use pgls_catalog::{Catalog, RelationInfo, Session, TypeInfo};
use pgls_query::{NodeEnum, QualifiedName};
use pgls_resolve::{
    DeclaredResult, Finding, FunctionContext, PlpgsqlNames, PlpgsqlScopes, PlpgsqlUsage,
    QueryOutput, Reference, Resolution, ResolveParams, ResultShape, SearchPathLookup,
    TransitionTable,
};
use rustc_hash::FxHashMap;

use pgls_query::Identifier;
use pgls_query::protobuf::{
    AConst, CreateFunctionStmt, Node, ObjectType, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlRowField,
    PLpgSqlStmt, PLpgSqlTrigtype, RangeVar, ScanToken, SelectStmt, Token, TypeName,
    p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query_ext::function_body::EmbeddedStatement;
use pgls_query_ext::plpgsql_body::{PlpgsqlBody, PlpgsqlLocations};
use pgls_query_ext::plpgsql_flow::PlpgsqlFlow;
use pgls_text_size::TextRange;

use crate::fix::StatementTokens;
use crate::linter_rule::LinterRule;
use pgls_walk::{AnalysableStatement, AnalysedFileContext};

/// The kind of file being analysed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileKind {
    /// No migrations directory is configured, so every rule runs.
    #[default]
    Unknown,
    /// The file is inside the configured migrations directory.
    Migration,
    /// A migrations directory is configured, but the file is not inside it.
    Other,
}

pub struct LinterRuleContext<'a, R: LinterRule> {
    stmt: &'a pgls_query::NodeEnum,
    /// Owned, so that the context can borrow the statement for as long as the statement context
    /// lives: [`StatementContext`] is invariant in its lifetime.
    options: R::Options,
    file_context: &'a AnalysedFileContext<'a>,
    statement: &'a StatementContext<'a>,
    /// See [`Self::needed_database`].
    needed_database: Cell<bool>,
}

impl<'a, R> LinterRuleContext<'a, R>
where
    R: LinterRule + Sized + 'static,
{
    pub fn new(
        stmt: &'a pgls_query::NodeEnum,
        options: R::Options,
        file_context: &'a AnalysedFileContext,
        statement: &'a StatementContext<'a>,
    ) -> Self {
        Self {
            stmt,
            options,
            file_context,
            statement,
            needed_database: Cell::new(false),
        }
    }

    /// Whether the rule used something that depends on the catalog, though it has no database
    /// snapshot. What it reports may then be another with one, e.g. because the database has the
    /// function whose volatility it didn't know. A rule that only read the statement reports the
    /// same with any catalog.
    ///
    /// Everything that hands out the catalog, or what was computed with it, notes that here,
    /// whatever the rule does with it, so a rule has to do nothing for it.
    pub(crate) fn needed_database(&self) -> bool {
        self.needed_database.get()
    }

    fn note_catalog_use(&self) {
        if !self.file_context.catalog().has_base() {
            self.needed_database.set(true);
        }
    }

    /// Returns the group that belongs to the current rule
    pub fn group(&self) -> &'static str {
        <R::Group as RuleGroup>::NAME
    }

    /// Returns the category that belongs to the current rule
    pub fn category(&self) -> RuleCategory {
        <<R::Group as RuleGroup>::Category as GroupCategory>::CATEGORY
    }

    /// Returns the AST root
    pub fn stmt(&self) -> &pgls_query::NodeEnum {
        self.stmt
    }

    pub fn file_context(&self) -> &AnalysedFileContext<'_> {
        self.note_catalog_use();
        self.file_context
    }

    /// The text of the current statement, if the caller provided it.
    pub fn sql(&self) -> Option<&str> {
        self.statement.stmt.sql.as_deref()
    }

    /// The catalog as it is before the current statement: the database snapshot plus the
    /// changes made by the statements before it.
    pub fn catalog(&self) -> &Catalog {
        self.note_catalog_use();
        self.file_context.catalog()
    }

    /// The session state (search path, transaction, locks, timeouts) before the current
    /// statement.
    pub fn session(&self) -> &Session {
        self.note_catalog_use();
        self.file_context.session()
    }

    /// Whether the relation was created earlier in the current transaction. Other transactions
    /// can't see it until the transaction commits, so its locks, scans and rewrites block no
    /// one. A relation that an earlier transaction created and committed isn't new. The name is
    /// resolved with the catalog, see [`Session::has_created_relation`].
    pub fn is_new_relation(&self, relation: &RangeVar) -> bool {
        // Which relation the name is depends on the catalog, but there is none to find in a
        // transaction that created nothing.
        let session = self.file_context.session();
        if !session.has_created_objects() {
            return false;
        }
        self.note_catalog_use();
        session.has_created_relation(relation, self.file_context.catalog())
    }

    /// Name resolution of the current statement against the catalog.
    ///
    /// Returns `None` without a database snapshot: typecheck rules only run with a database
    /// connection. The resolution is computed once per statement and shared by all rules.
    pub fn resolution(&self) -> Option<&Resolution> {
        self.note_catalog_use();
        self.statement.resolution(self.file_context)
    }

    /// The names of the current statement that Postgres looks up through the search path, see
    /// [`Resolution::lookups`]. They come from the same resolution as [`Self::resolution`], also
    /// without a database snapshot.
    ///
    /// Empty unless the rule sets [`LinterRule::READS_LOOKUPS`].
    pub fn lookups(&self) -> &[SearchPathLookup] {
        debug_assert!(
            R::READS_LOOKUPS,
            "rule {} reads lookups without READS_LOOKUPS",
            R::METADATA.name
        );
        self.note_catalog_use();
        self.statement.lookups(self.file_context)
    }

    /// The names of the current statement that resolve to exactly one object, see
    /// [`Resolution::references`]. Empty without a database snapshot, like
    /// [`Self::resolution`].
    ///
    /// Empty unless the rule sets [`LinterRule::READS_REFERENCES`] for the statement.
    pub fn references(&self) -> &[Reference] {
        debug_assert!(
            R::READS_REFERENCES != crate::CollectReferences::None,
            "rule {} reads references without READS_REFERENCES",
            R::METADATA.name
        );
        self.resolution()
            .map_or(&[], |resolution| resolution.references.as_slice())
    }

    /// The output of the current statement's query, see [`Resolution::output`]. Unlike
    /// [`Self::resolution`], also without a database snapshot, where the catalog knows the
    /// objects that the file creates. The statement is resolved on the first call.
    pub fn output(&self) -> Option<&QueryOutput> {
        self.note_catalog_use();
        self.statement.output(self.file_context)
    }

    /// The findings of the name resolution of the current statement, see [`Self::resolution`].
    pub fn findings(&self) -> impl Iterator<Item = &Finding> {
        self.resolution()
            .into_iter()
            .flat_map(|resolution| &resolution.findings)
    }

    /// The PL/pgSQL function that the current statement creates, or the `DO` block it is, with
    /// the analyses that the rules over whole functions share. Set for the rules with
    /// [`RuleScope::PlpgsqlFunction`](crate::RuleScope::PlpgsqlFunction), which only run where
    /// it is, and [`RuleScope::StatementAndPlpgsqlFunction`](crate::RuleScope::StatementAndPlpgsqlFunction).
    pub fn plpgsql(&self) -> Option<&PlpgsqlFunctionContext<'a>> {
        self.statement.plpgsql.as_ref()
    }

    /// The SQL function whose body the current statement is in, if it is in one.
    pub fn function(&self) -> Option<&FunctionContext> {
        self.statement.stmt.function.as_ref()
    }

    /// The actions of the `ALTER FUNCTION` and `ALTER PROCEDURE` statements after the current
    /// statement, `create`, that alter the function it creates, in order, see
    /// [`Catalog::is_function_of`]. They follow the function when a `RENAME TO` or `SET SCHEMA`
    /// gives it a new name, and stop at a `DROP FUNCTION` of it or a `DROP SCHEMA ... CASCADE` of
    /// its schema ([`Catalog::drops_schema_of`]): the statements after it are of another
    /// function. A statement that names a procedure as a `FUNCTION`, or the reverse, doesn't
    /// find it. `None` if a later `CREATE OR REPLACE` replaces the function along with
    /// its options ([`ProcedureCreate`]): the rules check that statement instead.
    ///
    /// Cost: a binary search for the later statements of functions with the name, see
    /// [`AnalysedFileContext::later_function_stmts`], and one more for each rename, and a
    /// comparison of their argument types. Each rename starts after the statement that renames,
    /// so each statement is looked at once at most. Before each of them, a binary search for the
    /// schema drops since the one before, see [`AnalysedFileContext::schema_drops_between`].
    ///
    /// [`ProcedureCreate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L376
    pub fn later_function_actions<'c>(
        &self,
        create: &'c CreateFunctionStmt,
    ) -> Option<Vec<&'a [Node]>>
    where
        'a: 'c,
    {
        let catalog = self.catalog();
        let search_path = self.session().search_path();
        let mut actions = Vec::new();
        // The name the function has after the statements so far.
        let Some(mut function) = QualifiedName::of(&create.funcname) else {
            return Some(actions);
        };
        let mut after = None;
        'renamed: loop {
            for (position, stmt) in self.file_context.later_function_stmts(function.name, after) {
                // The function had its options until its schema was dropped.
                if self
                    .file_context
                    .schema_drops_between(after, position)
                    .any(|drop| catalog.drops_schema_of(function, drop, search_path))
                {
                    break 'renamed;
                }
                after = Some(position);
                if let NodeEnum::CreateFunctionStmt(replacing) = stmt {
                    // Without `OR REPLACE`, Postgres rejects the statement and the function stays.
                    let inputs = Some(replacing.input_types());
                    let kind = if replacing.is_procedure {
                        ObjectType::ObjectProcedure
                    } else {
                        ObjectType::ObjectFunction
                    };
                    if replacing.replace
                        && catalog.is_function_of(
                            create,
                            function,
                            kind,
                            &replacing.funcname,
                            inputs,
                            search_path,
                        )
                    {
                        return None;
                    }
                    continue;
                }
                let Some(kind) = stmt.function_object_type() else {
                    continue;
                };
                let is_function = stmt.function_objects().any(|object| {
                    catalog.is_function_of(
                        create,
                        function,
                        kind,
                        &object.objname,
                        object.input_types(),
                        search_path,
                    )
                });
                if !is_function {
                    continue;
                }
                match stmt {
                    NodeEnum::AlterFunctionStmt(alter) => actions.push(alter.actions.as_slice()),
                    NodeEnum::RenameStmt(rename) => {
                        function.name = &rename.newname;
                        continue 'renamed;
                    }
                    NodeEnum::AlterObjectSchemaStmt(stmt) => {
                        function.schema = Some(&stmt.newschema);
                    }
                    // The function had its options until here.
                    NodeEnum::DropStmt(_) => break 'renamed,
                    _ => {}
                }
            }
            break;
        }
        Some(actions)
    }

    /// Whether the current statement runs in a transaction block. A statement in a function body
    /// runs in the transaction of the statement that calls the function. Otherwise, see
    /// [`AnalysedFileContext::in_transaction`].
    pub fn in_transaction(&self) -> bool {
        self.statement.stmt.function.is_some() || self.file_context.in_transaction()
    }

    /// Whether the current statement is one of the body of a `DO` block, which runs with the
    /// migration, see [`AnalysedFileContext::in_do_block`].
    pub fn in_do_block(&self) -> bool {
        self.file_context.in_do_block()
    }

    /// Whether [`Self::in_transaction`] is known, rather than assumed because we don't know how
    /// the migration tool runs the file.
    pub fn knows_transaction(&self) -> bool {
        self.statement.stmt.function.is_some()
            || self.file_context.session().in_transaction().is_some()
    }

    /// The tokens of the current statement, to compute the edits of fixes. `None` if the
    /// statement text isn't known.
    pub fn tokens(&self) -> Option<StatementTokens<'_>> {
        self.statement.tokens()
    }

    /// Returns the metadata of the rule
    ///
    /// The metadata contains information about the rule, such as the name, version, language, and whether it is recommended.
    pub fn metadata(&self) -> &RuleMetadata {
        &R::METADATA
    }

    /// It retrieves the options that belong to a rule, if they exist.
    ///
    /// In order to retrieve a typed data structure, you have to create a deserializable
    /// data structure and define it inside the generic type `type Options` of the [LinterRule]
    ///
    pub fn options(&self) -> &R::Options {
        &self.options
    }
}

/// Per-statement state shared by all rules that run on a statement.
pub struct StatementContext<'a> {
    stmt: &'a AnalysableStatement,
    /// Whether an enabled rule reads the [`Resolution::lookups`].
    collect_lookups: bool,
    /// The tokens of the statement without its comments, and the comments.
    tokens: OnceCell<Option<(Vec<ScanToken>, Vec<ScanToken>)>>,
    /// The PL/pgSQL function that the statement creates or is, see
    /// [`LinterRuleContext::plpgsql`].
    plpgsql: Option<PlpgsqlFunctionContext<'a>>,
}

impl<'a> StatementContext<'a> {
    pub fn new(stmt: &'a AnalysableStatement, collect_lookups: bool) -> Self {
        Self {
            stmt,
            collect_lookups,
            tokens: OnceCell::new(),
            plpgsql: None,
        }
    }

    /// Sets the body of the PL/pgSQL function that the statement creates or is, see
    /// [`AnalysableStatement::plpgsql_body`], and the statements of its body, see
    /// [`AnalysableStatement::body_statements`]. Unset where the body doesn't compile.
    pub fn with_plpgsql(
        mut self,
        body: Option<&'a PlpgsqlBody>,
        body_statements: &'a [AnalysableStatement],
    ) -> Self {
        self.plpgsql =
            body.and_then(|body| PlpgsqlFunctionContext::new(self.stmt, body, body_statements));
        self
    }

    /// The PL/pgSQL function that the statement creates or is, if it was set.
    pub fn plpgsql(&self) -> Option<&PlpgsqlFunctionContext<'a>> {
        self.plpgsql.as_ref()
    }

    pub(crate) fn tokens(&self) -> Option<StatementTokens<'_>> {
        let sql = self.stmt.sql.as_deref()?;
        let (tokens, comments) = self
            .tokens
            .get_or_init(|| {
                let scan = pgls_query::scan(sql).ok()?;
                Some(scan.tokens.into_iter().partition(|token| {
                    !matches!(token.token(), Token::SqlComment | Token::CComment)
                }))
            })
            .as_ref()?;
        Some(StatementTokens::new(sql, tokens, comments))
    }

    /// The name resolution of the statement, `None` without a database snapshot. It is the
    /// walk's resolution of the statement, see [`AnalysedFileContext::resolution`], which the
    /// catalog reuses for the columns of views and `CREATE TABLE AS`.
    pub fn resolution(&self, file_context: &'a AnalysedFileContext) -> Option<&'a Resolution> {
        if !file_context.catalog().has_base() {
            return None;
        }
        Some(file_context.resolution(self.stmt))
    }

    pub fn lookups(&self, file_context: &'a AnalysedFileContext) -> &'a [SearchPathLookup] {
        // Without a database snapshot, the resolution is only needed for the lookups.
        if !file_context.catalog().has_base() && !self.collect_lookups {
            return &[];
        }
        &file_context.resolution(self.stmt).lookups
    }

    /// The output of the statement's query, also without a database snapshot.
    pub fn output(&self, file_context: &'a AnalysedFileContext) -> Option<&'a QueryOutput> {
        file_context.resolution(self.stmt).output.as_ref()
    }
}

/// An expression of a PL/pgSQL function, or an argument of a cursor, as the `SELECT` that Postgres
/// parses it as, see [`PlpgsqlFunctionContext::selects`].
#[derive(Debug)]
pub struct PlpgsqlSelect<'a> {
    pub expr: &'a PLpgSqlExpr,
    /// For an argument of a cursor, its index in the arguments of `expr`, see
    /// [`PlpgsqlLocations::arguments`].
    argument: Option<usize>,
    /// A [`NodeEnum::SelectStmt`], see [`Self::select`].
    statement: Arc<NodeEnum>,
}

impl PlpgsqlSelect<'_> {
    pub fn select(&self) -> &SelectStmt {
        let NodeEnum::SelectStmt(select) = self.statement.as_ref() else {
            unreachable!("`PlpgsqlFunctionContext::selects` keeps the `SELECT`s");
        };
        select
    }
}

/// A PL/pgSQL function or `DO` block that the rules over whole functions run on, see
/// [`RuleScope::PlpgsqlFunction`](crate::RuleScope::PlpgsqlFunction). The analyses are
/// computed on the first call and shared by the rules.
///
/// The ranges are relative to the statement, like the spans of diagnostics.
pub struct PlpgsqlFunctionContext<'a> {
    stmt: &'a AnalysableStatement,
    body: &'a PlpgsqlBody,
    function: &'a PLpgSqlFunction,
    body_statements: &'a [AnalysableStatement],
    locations: OnceCell<PlpgsqlLocations<'a>>,
    flow: OnceCell<PlpgsqlFlow>,
    queries: OnceCell<Vec<Option<Arc<NodeEnum>>>>,
    dynamic_queries: OnceCell<Vec<Vec<PlpgsqlDynamicQuery>>>,
    scopes: OnceCell<Option<PlpgsqlScopes<'a>>>,
    selects: OnceCell<Vec<PlpgsqlSelect<'a>>>,
    usage: OnceCell<PlpgsqlUsage>,
    /// The index of each expression in [`Self::expressions`], by its address.
    expression_indices: OnceCell<FxHashMap<*const PLpgSqlExpr, usize>>,
    /// Each expression of [`Self::expressions`], resolved on first use, see [`Self::resolved`].
    resolved: OnceCell<Vec<OnceCell<Option<ResolvedExpression>>>>,
    datum_types: OnceCell<Vec<Option<Type>>>,
    result: OnceCell<Option<ResultShape>>,
    transition_tables: OnceCell<Option<Vec<TransitionTable>>>,
    trigger_row: OnceCell<Option<Arc<TypeInfo>>>,
}

/// A statement of the SQL that a statement of a PL/pgSQL function runs as dynamic SQL whose
/// query is a string constant, like `insert into t values (1)` of
/// `EXECUTE 'insert into t values (1)'`, see [`PlpgsqlFunctionContext::dynamic_queries`].
pub struct PlpgsqlDynamicQuery {
    /// Where the statement is in the string constant.
    pub range: TextRange,
    pub root: Arc<NodeEnum>,
    /// The index of the statement of the function that runs it in
    /// [`PLpgSqlFunction::statements`].
    statement: usize,
    /// What it returns, resolved on first use, see [`PlpgsqlFunctionContext::dynamic_output`].
    output: OnceCell<Option<QueryOutput>>,
}

/// A statement of a PL/pgSQL function that assigns the rows of a query to a list of variables,
/// see [`PlpgsqlFunctionContext::row_targets`].
pub struct PlpgsqlRowTarget<'a> {
    /// The index of the statement in [`PLpgSqlFunction::statements`].
    pub statement: usize,
    /// Where a rule reports on it: the statement, or the query in the string constant of dynamic
    /// SQL.
    pub range: Option<TextRange>,
    /// The variables, in order.
    pub fields: &'a [PLpgSqlRowField],
    /// What the query returns.
    pub output: &'a QueryOutput,
}

/// A value that a PL/pgSQL function assigns to a variable or returns, see
/// [`PlpgsqlFunctionContext::assignments`].
pub struct PlpgsqlAssignment {
    /// Where the assignment is: its statement, or the variable's default.
    pub range: Option<TextRange>,
    pub target: PlpgsqlTarget,
    /// The type of the variable or of the result.
    pub target_type: TypeId,
    /// The type of the value.
    pub source: Type,
    /// Whether the value is a constant, whose cast the planner folds, see
    /// [`ResolvedExpression::is_constant`]. The columns of a query are cast when the statement
    /// runs.
    pub constant: bool,
}

/// What a PL/pgSQL function assigns a value to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlTarget {
    /// The variable with this `dno`.
    Variable(usize),
    /// The result of the function, or a row of a `SETOF` function: `RETURN` and `RETURN NEXT`.
    Result,
}

/// A value that a `RETURN` or `RETURN NEXT` of a PL/pgSQL function returns, see
/// [`PlpgsqlFunctionContext::returns`].
pub struct PlpgsqlReturn<'a> {
    /// The index of the statement in [`PLpgSqlFunction::statements`].
    pub statement: usize,
    /// Whether it is a `RETURN NEXT`, which adds a row to the result of a `SETOF` function.
    pub next: bool,
    pub value: PlpgsqlReturnValue<'a>,
}

/// What a `RETURN` returns, see [`PlpgsqlReturn`].
pub enum PlpgsqlReturnValue<'a> {
    /// A variable by its `dno`, like `RETURN total`, which PL/pgSQL returns without an expression.
    Variable(usize),
    Expression(&'a ResolvedExpression),
}

/// An expression of a PL/pgSQL function, parsed and resolved, see
/// [`PlpgsqlFunctionContext::resolved`].
pub struct ResolvedExpression {
    /// The statement that Postgres parses the expression as, see [`PLpgSqlExpr::statement`].
    pub statement: Arc<NodeEnum>,
    /// What its query returns, see [`Resolution::output`].
    pub output: Option<QueryOutput>,
}

impl ResolvedExpression {
    /// The type of the value of an expression that isn't a statement, if it is certain: of its
    /// only column.
    pub fn value_type(&self) -> Option<&Type> {
        let [target] = self.output.as_ref()?.targets.as_slice() else {
            return None;
        };
        match target.columns.as_deref()? {
            [column] => column.ty.as_ref(),
            _ => None,
        }
    }

    /// Whether the value is a constant, like `1` or `'a'::text`, whose casts the planner folds
    /// ([`eval_const_expressions`]).
    ///
    /// [`eval_const_expressions`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/optimizer/util/clauses.c#L2279
    pub fn is_constant(&self) -> bool {
        self.constant().is_some()
    }

    /// Whether the value is `NULL`, maybe with a cast, which PL/pgSQL assigns and returns
    /// without converting it.
    pub fn is_null(&self) -> bool {
        self.constant().is_some_and(|constant| constant.isnull)
    }

    /// The constant that the value is, without its cast.
    fn constant(&self) -> Option<&AConst> {
        let NodeEnum::SelectStmt(select) = self.statement.as_ref() else {
            return None;
        };
        let [target] = select.target_list.as_slice() else {
            return None;
        };
        let Some(NodeEnum::ResTarget(target)) = &target.node else {
            return None;
        };
        let mut value = target.val.as_deref()?.node.as_ref()?;
        if let NodeEnum::TypeCast(cast) = value {
            value = cast.arg.as_deref()?.node.as_ref()?;
        }
        match value {
            NodeEnum::AConst(constant) => Some(constant),
            _ => None,
        }
    }
}

impl<'a> PlpgsqlFunctionContext<'a> {
    /// The function of `body`, the body of the function that `stmt` creates or is, with the
    /// statements of its body, see [`AnalysableStatement::body_statements`], before any
    /// analysis. `None` if the body doesn't compile.
    pub(crate) fn new(
        stmt: &'a AnalysableStatement,
        body: &'a PlpgsqlBody,
        body_statements: &'a [AnalysableStatement],
    ) -> Option<Self> {
        Some(Self {
            stmt,
            body,
            function: body.function()?,
            body_statements,
            locations: OnceCell::new(),
            flow: OnceCell::new(),
            queries: OnceCell::new(),
            dynamic_queries: OnceCell::new(),
            scopes: OnceCell::new(),
            selects: OnceCell::new(),
            usage: OnceCell::new(),
            expression_indices: OnceCell::new(),
            resolved: OnceCell::new(),
            datum_types: OnceCell::new(),
            result: OnceCell::new(),
            transition_tables: OnceCell::new(),
            trigger_row: OnceCell::new(),
        })
    }

    /// libpg_query's parse tree of the function, see [`pgls_query::parse_plpgsql`].
    pub fn function(&self) -> &'a PLpgSqlFunction {
        self.function
    }

    /// The statements and expressions of the body as the analyser lints them, already parsed,
    /// see [`AnalysableStatement::body_statements`]. Empty where the caller passed none.
    pub fn body_statements(&self) -> &'a [AnalysableStatement] {
        self.body_statements
    }

    /// The body in the text of the statement, which the function is compiled from.
    pub fn body(&self) -> &'a PlpgsqlBody {
        self.body
    }

    /// Where the body is in the statement: where a rule reports what has no location of its own.
    pub fn body_range(&self) -> TextRange {
        self.body.range()
    }

    /// Where the statements, expressions and variables of the function are in the statement,
    /// see [`PlpgsqlBody::locate`]. Its statements are in the order of
    /// [`PLpgSqlFunction::statements`].
    ///
    /// Cost: O(body), once.
    pub fn locations(&self) -> &PlpgsqlLocations<'a> {
        self.locations
            .get_or_init(|| self.body.locate(self.function))
    }

    /// The tree of `embedded`, a statement or expression of the body that [`Self::locations`]
    /// found: that of the statement of [`Self::body_statements`] with its range and text, which
    /// the walk parsed, or else `embedded` parsed. `None` if it doesn't parse.
    ///
    /// Cost: O(log body statements) and a comparison of the text, or a parse where the walk has
    /// no such statement, like where the caller passed no body statements.
    fn parsed(&self, embedded: &EmbeddedStatement) -> Option<Arc<NodeEnum>> {
        let range = embedded.range + self.stmt.range.start();
        let first = self
            .body_statements
            .partition_point(|stmt| stmt.range.start() < range.start());
        let walked = self
            .body_statements
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|stmt| stmt.range.start() == range.start())
            .find(|stmt| stmt.range == range && stmt.sql.as_deref() == Some(embedded.sql.as_str()));
        match walked {
            Some(stmt) => Some(Arc::clone(&stmt.root)),
            None => pgls_query::parse(&embedded.sql)
                .ok()?
                .into_root()
                .map(Arc::new),
        }
    }

    /// Where the statement at `index` of [`PLpgSqlFunction::statements`] is, or else the body:
    /// where a rule reports a finding on the statement.
    pub fn statement_range(&self, index: usize) -> Option<TextRange> {
        self.locations()
            .statements
            .get(index)
            .and_then(|location| location.range)
            .or(Some(self.body_range()))
    }

    /// Where control can go in the function, see [`PlpgsqlFlow`]. Its statements are in the order
    /// of [`PLpgSqlFunction::statements`].
    ///
    /// Cost: O(statements), once.
    pub fn flow(&self) -> &PlpgsqlFlow {
        self.flow.get_or_init(|| PlpgsqlFlow::of(self.function))
    }

    /// The SQL statement that each statement of the function runs, parsed: see
    /// [`PLpgSqlFunction::query_of`], with the queries of bound cursors. `None` for the
    /// statements that run none and where it doesn't parse. Dynamic SQL is in
    /// [`Self::dynamic_queries`]. In the order of [`PLpgSqlFunction::statements`].
    ///
    /// Cost: [`Self::parsed`] for each such statement, once.
    pub fn queries(&self) -> &[Option<Arc<NodeEnum>>] {
        self.queries.get_or_init(|| {
            let locations = self.locations();
            self.function
                .statements()
                .map(|stmt| {
                    let query = self.function.query_of(stmt)?;
                    match locations
                        .expression(query)
                        .filter(|embedded| embedded.sql == query.query)
                    {
                        Some(embedded) => self.parsed(embedded),
                        None => pgls_query::parse(&query.query)
                            .ok()?
                            .into_root()
                            .map(Arc::new),
                    }
                })
                .collect()
        })
    }

    /// The string constant that the dynamic SQL of the statement at `index` of
    /// [`PLpgSqlFunction::statements`] runs: its query, or the value of the variable that its
    /// query names, if that is certainly a string constant, see
    /// [`StatementLocation::dynamic_value`].
    ///
    /// [`StatementLocation::dynamic_value`]: pgls_query_ext::plpgsql_body::StatementLocation::dynamic_value
    pub fn dynamic_value(&self, index: usize) -> Option<&'a PLpgSqlExpr> {
        self.locations().statements.get(index)?.dynamic_value
    }

    /// The statements of the dynamic SQL that each statement of the function runs, parsed, if
    /// it is a string constant, see [`Self::dynamic_value`]: see
    /// [`StatementLocation::dynamic_sql`]. Empty for the statements that run none, whose SQL isn't
    /// a constant, and where a statement of it doesn't parse, as Postgres parses the whole string
    /// before it runs any. In the order of [`PLpgSqlFunction::statements`].
    ///
    /// Cost: [`Self::parsed`] for each statement of constant dynamic SQL, once.
    ///
    /// [`StatementLocation::dynamic_sql`]: pgls_query_ext::plpgsql_body::StatementLocation::dynamic_sql
    pub fn dynamic_queries(&self) -> &[Vec<PlpgsqlDynamicQuery>] {
        self.dynamic_queries.get_or_init(|| {
            self.locations()
                .statements
                .iter()
                .enumerate()
                .map(|(statement, location)| {
                    location
                        .dynamic_sql
                        .iter()
                        .map(|embedded| {
                            Some(PlpgsqlDynamicQuery {
                                range: embedded.range,
                                root: self.parsed(embedded)?,
                                statement,
                                output: OnceCell::new(),
                            })
                        })
                        .collect::<Option<Vec<_>>>()
                        .unwrap_or_default()
                })
                .collect()
        })
    }

    /// The statement of the constant dynamic SQL of the statement at `index` of
    /// [`PLpgSqlFunction::statements`], if it is a single one, see [`Self::dynamic_queries`]:
    /// the query of `EXECUTE ... INTO`, `RETURN QUERY EXECUTE`, `OPEN ... FOR EXECUTE` and
    /// `FOR ... IN EXECUTE`.
    pub fn dynamic_query(&self, index: usize) -> Option<&PlpgsqlDynamicQuery> {
        match self.dynamic_queries().get(index)?.as_slice() {
            [query] => Some(query),
            _ => None,
        }
    }

    /// The statements of the constant dynamic SQL of the statement at `index`, see
    /// [`Self::dynamic_queries`], up to the first that may change the catalog: a utility
    /// statement or a `SELECT INTO`. Postgres parses each statement of the string of `EXECUTE`
    /// and `RETURN QUERY EXECUTE` only when it runs it, after the ones before it ran
    /// ([`_SPI_execute_plan`]), and [`Self::dynamic_output`] resolves them against the catalog
    /// before the function.
    ///
    /// [`_SPI_execute_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2509
    pub fn typed_dynamic_queries(&self, index: usize) -> &[PlpgsqlDynamicQuery] {
        let queries = self
            .dynamic_queries()
            .get(index)
            .map_or(&[][..], Vec::as_slice);
        let end = queries
            .iter()
            .position(|query| match query.root.as_ref() {
                NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_some(),
                root => root.utility_returns_tuples().is_some(),
            })
            .map_or(queries.len(), |last| last + 1);
        queries.get(..end).unwrap_or_default()
    }

    /// What `query`, a statement of [`Self::dynamic_queries`], returns, resolved against the
    /// catalog before the statement without the names of the function, like Postgres parses it
    /// when it runs, and with the values of the `USING` clause of its statement as `$n`, see
    /// [`FunctionContext::dynamic_sql`]. The values see `NEW` and `OLD` like
    /// [`Self::resolved`]. `None` if the function's parameters can't be read.
    ///
    /// Cost: a resolution of the statement, once, and one of the value of `USING` that each
    /// `$n` reads, and [`Self::with_trigger_row`].
    pub fn dynamic_output<'q>(
        &self,
        query: &'q PlpgsqlDynamicQuery,
        file_context: &AnalysedFileContext,
    ) -> Option<&'q QueryOutput> {
        query
            .output
            .get_or_init(|| {
                let expressions = self.expressions();
                let (_, scope) = expressions.first()?;
                let stmt = self.locations().statements.get(query.statement)?.stmt;
                let function = scope.dynamic_sql(stmt, |value| {
                    let (_, context) = expressions.get(self.expression_index(value)?)?;
                    Some(context.clone())
                });
                let trigger_context = self.with_trigger_row(&function, file_context);
                pgls_resolve::resolve(ResolveParams {
                    stmt: &query.root,
                    catalog: file_context.catalog(),
                    search_path: file_context.session().search_path(),
                    function: Some(trigger_context.as_ref().unwrap_or(&function)),
                    transition_tables: None,
                    sql: None,
                    collect_references: false,
                    collect_lookups: false,
                })
                .output
            })
            .as_ref()
    }

    /// The `SELECT` that Postgres parses each expression of the function as, see
    /// [`PLpgSqlExpr::select`], in the order of [`PLpgSqlFunction::expressions`]. The arguments of
    /// a cursor, which PL/pgSQL writes as a select list with a label for each named argument (see
    /// [`PLpgSqlStmt::cursor_arguments`]), are each a `SELECT` of their value in place of their
    /// expression, like PL/pgSQL checks them, where they were found, see
    /// [`PlpgsqlLocations::arguments`]. Not the SQL statements, and not what doesn't parse.
    ///
    /// Cost: [`Self::parsed`] for each expression and argument, once.
    pub fn selects(&self) -> &[PlpgsqlSelect<'a>] {
        self.selects.get_or_init(|| {
            let locations = self.locations();
            let arguments: Vec<&PLpgSqlExpr> = self
                .function
                .statements()
                .filter_map(PLpgSqlStmt::cursor_arguments)
                .collect();
            let is_select =
                |statement: &Arc<NodeEnum>| matches!(**statement, NodeEnum::SelectStmt(_));
            let mut selects = Vec::new();
            for expr in self.function.expressions() {
                if expr.is_statement() {
                    continue;
                }
                if !arguments.iter().any(|args| std::ptr::eq(*args, expr)) {
                    let statement = match locations.expression(expr) {
                        Some(embedded) => self.parsed(embedded),
                        None => expr
                            .select()
                            .map(|select| Arc::new(NodeEnum::SelectStmt(Box::new(select)))),
                    };
                    selects.extend(statement.filter(is_select).map(|statement| PlpgsqlSelect {
                        expr,
                        argument: None,
                        statement,
                    }));
                    continue;
                }
                for (index, argument) in locations.arguments(expr).iter().enumerate() {
                    selects.extend(self.parsed(argument).filter(is_select).map(|statement| {
                        PlpgsqlSelect {
                            expr,
                            argument: Some(index),
                            statement,
                        }
                    }));
                }
            }
            selects
        })
    }

    /// Where `select`, one of [`Self::selects`], is in the statement. `None` where it wasn't
    /// found.
    pub fn select_statement(&self, select: &PlpgsqlSelect) -> Option<&EmbeddedStatement> {
        let locations = self.locations();
        match select.argument {
            Some(index) => locations.arguments(select.expr).get(index),
            None => locations.expression(select.expr),
        }
    }

    /// Where `select`, one of [`Self::selects`], is, or else the body: where a rule reports a
    /// finding on it.
    pub fn select_range(&self, select: &PlpgsqlSelect) -> Option<TextRange> {
        self.select_statement(select)
            .map(|statement| statement.range)
            .or(Some(self.body_range()))
    }

    /// The names in scope at each expression of the function, in the order of
    /// [`PLpgSqlFunction::expressions`], see [`FunctionContext::plpgsql`]. Empty if a parameter
    /// of the function can't be read.
    ///
    /// Cost: one walk over the statements and a scan of the body, once.
    pub fn expressions(&self) -> &[(&'a PLpgSqlExpr, FunctionContext)] {
        self.scopes()
            .map(|scopes| scopes.expressions.as_slice())
            .unwrap_or_default()
    }

    /// The names that the function declares: its variables in their blocks, see
    /// [`PlpgsqlNames::declared_variables`]. `None` if a parameter of the function can't be read.
    ///
    /// Cost: shared with [`Self::expressions`].
    pub fn names(&self) -> Option<&PlpgsqlNames> {
        self.scopes().map(|scopes| scopes.names.as_ref())
    }

    fn scopes(&self) -> Option<&PlpgsqlScopes<'a>> {
        self.scopes
            .get_or_init(|| {
                // The rules don't read the targets of statements.
                PlpgsqlNames::of(&self.stmt.root, self.body, &self.locations().variables, &[])
            })
            .as_ref()
    }

    /// Which variables the function may read and which it assigns, by `dno`, see
    /// [`PlpgsqlUsage`]. Without the names in scope at its expressions, any variable may be read.
    ///
    /// Cost: [`Self::expressions`], then one walk over the statements and a scan of each
    /// expression, once.
    pub fn usage(&self) -> &PlpgsqlUsage {
        self.usage
            .get_or_init(|| PlpgsqlUsage::of(self.function, self.expressions()))
    }

    /// Where the variable `dno` is declared, by its name, or else the body. `None` without the
    /// text of the statement.
    pub fn variable_range(&self, dno: usize) -> Option<TextRange> {
        self.locations()
            .variables
            .get(dno)
            .and_then(|location| location.name)
            .or(Some(self.body_range()))
    }

    /// Where the name of the parameter `index` of the `CREATE FUNCTION` or `CREATE PROCEDURE` is
    /// in the statement, which `tokens` are of, or its first token if it has no name; else the
    /// body. Its variable is the datum `index`: PL/pgSQL declares the parameters first, in order,
    /// `OUT` and `TABLE` ones too ([`plpgsql_compile_callback`]).
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L167
    pub fn parameter_range(
        &self,
        index: usize,
        tokens: Option<StatementTokens<'_>>,
    ) -> Option<TextRange> {
        let name_range = || {
            let pgls_query::NodeEnum::CreateFunctionStmt(create) = &*self.stmt.root else {
                return None;
            };
            let Some(pgls_query::NodeEnum::FunctionParameter(parameter)) =
                &create.parameters.get(index)?.node
            else {
                return None;
            };
            let tokens = tokens?;
            // The parameter starts with its mode or its name.
            let start = tokens.at(parameter.location)?;
            if parameter.name.is_empty() {
                return Some(tokens.range(start));
            }
            (start..start + 2)
                .filter(|&token| tokens.kind(token).is_some())
                .find(|&token| Identifier::new(tokens.text(token)).name() == parameter.name)
                .map(|token| tokens.range(token))
        };
        name_range().or(Some(self.body_range()))
    }

    /// `expr`, an expression of the function, parsed and resolved against the catalog before
    /// the statement, with the names in scope at it. `NEW` and `OLD` have the type that
    /// [`Self::datum_types`] gives them. `None` where it doesn't parse, and if the function's
    /// parameters can't be read.
    ///
    /// Cost: [`Self::parsed`] and a resolution of the expression, once, and
    /// [`Self::with_trigger_row`].
    pub fn resolved(
        &self,
        expr: &PLpgSqlExpr,
        file_context: &AnalysedFileContext,
    ) -> Option<&ResolvedExpression> {
        let expressions = self.expressions();
        let index = self.expression_index(expr)?;
        self.resolved
            .get_or_init(|| expressions.iter().map(|_| OnceCell::new()).collect())
            .get(index)?
            .get_or_init(|| {
                let (expr, function) = expressions.get(index)?;
                let statement = match self.locations().expression(expr) {
                    Some(embedded) => self.parsed(embedded)?,
                    None => Arc::new(expr.statement()?),
                };
                let trigger_context = self.with_trigger_row(function, file_context);
                let output = pgls_resolve::resolve(ResolveParams {
                    stmt: &statement,
                    catalog: file_context.catalog(),
                    search_path: file_context.session().search_path(),
                    function: Some(trigger_context.as_ref().unwrap_or(function)),
                    transition_tables: self.transition_tables(file_context),
                    sql: None,
                    collect_references: false,
                    collect_lookups: false,
                })
                .output;
                Some(ResolvedExpression { statement, output })
            })
            .as_ref()
    }

    /// `function`, the context of an expression of this function or of its dynamic SQL, with
    /// [`Self::trigger_row`] as `NEW` and `OLD`. `None` if this isn't a trigger function for
    /// `INSERT`, `UPDATE` and `DELETE`, or the row isn't known.
    ///
    /// Cost: [`Self::trigger_row`], once, and for a trigger function whose table is known a copy
    /// of the names in scope, see [`FunctionContext::with_trigger_row`].
    fn with_trigger_row(
        &self,
        function: &FunctionContext,
        file_context: &AnalysedFileContext,
    ) -> Option<FunctionContext> {
        let row = self.trigger_row(file_context)?;
        Some(function.with_trigger_row(row.clone()))
    }

    /// The row type of the table of the triggers that run this trigger function, `NEW` and
    /// `OLD`, see [`AnalysedFileContext::trigger_row`]. `None` for a function that isn't a
    /// trigger function for `INSERT`, `UPDATE` and `DELETE`, and if it isn't known.
    ///
    /// Cost: [`AnalysedFileContext::trigger_row`], once.
    fn trigger_row(&self, file_context: &AnalysedFileContext) -> Option<&Arc<TypeInfo>> {
        self.trigger_row
            .get_or_init(|| file_context.trigger_row(self.dml_trigger_name()?, self.relid()))
            .as_ref()
    }

    /// The names in scope at `expr`, an expression of the function, see [`Self::expressions`].
    pub fn scope(&self, expr: &PLpgSqlExpr) -> Option<&FunctionContext> {
        let index = self.expression_index(expr)?;
        self.expressions().get(index).map(|(_, scope)| scope)
    }

    /// The index of `expr` in [`Self::expressions`].
    fn expression_index(&self, expr: &PLpgSqlExpr) -> Option<usize> {
        self.expression_indices
            .get_or_init(|| {
                self.expressions()
                    .iter()
                    .enumerate()
                    .map(|(index, (expr, _))| (std::ptr::from_ref(*expr), index))
                    .collect()
            })
            .get(&std::ptr::from_ref(expr))
            .copied()
    }

    /// The statements that assign the rows of a query to a list of variables: `INTO` of a SQL
    /// statement and the targets of a `FOR` loop over a query, also of constant dynamic SQL, see
    /// [`Self::dynamic_query`]; for `EXECUTE ... INTO`, of its last statement, whose rows `INTO`
    /// takes, see [`Self::typed_dynamic_queries`]; and `FETCH ... INTO` of a bound cursor, see
    /// [`PLpgSqlFunction::fetch_query`]. A single record target takes the whole row, and isn't
    /// one.
    ///
    /// Cost: [`Self::resolved`] or [`Self::dynamic_output`] of the query of each such statement.
    pub fn row_targets(&self, file_context: &AnalysedFileContext) -> Vec<PlpgsqlRowTarget<'_>> {
        let function = self.function;
        function
            .statements()
            .enumerate()
            .filter_map(|(statement, stmt)| {
                let (target, query) = match stmt.node.as_ref()? {
                    Stmt::StmtExecsql(execsql) if execsql.into => {
                        (execsql.target_dno, execsql.sqlstmt.as_ref())
                    }
                    Stmt::StmtFors(fors) => (fors.var_dno, fors.query.as_ref()),
                    Stmt::StmtFetch(fetch) => (fetch.target_dno, Some(function.fetch_query(stmt)?)),
                    Stmt::StmtDynexecute(execute) if execute.into => (execute.target_dno, None),
                    Stmt::StmtDynfors(fors) => (fors.var_dno, None),
                    _ => return None,
                };
                let datum = function.datums.get(usize::try_from(target).ok()?)?;
                let Some(Datum::Row(row)) = &datum.node else {
                    return None;
                };
                // Postgres compiles a single variable of a composite type as a record, which
                // takes the whole row. libpg_query compiles one whose type it doesn't know, like
                // `t%ROWTYPE`, as a list of one variable.
                if let [field] = row.fields.as_slice()
                    && !self.is_scalar(field.varno, file_context)
                {
                    return None;
                }
                let (range, output) = match query {
                    Some(query) => (
                        self.statement_range(statement),
                        self.resolved(query, file_context)?.output.as_ref()?,
                    ),
                    None => {
                        let query = match stmt.node.as_ref()? {
                            Stmt::StmtDynexecute(_) => {
                                let typed = self.typed_dynamic_queries(statement);
                                let all = self.dynamic_queries().get(statement)?;
                                typed.last().filter(|_| typed.len() == all.len())?
                            }
                            _ => self.dynamic_query(statement)?,
                        };
                        (Some(query.range), self.dynamic_output(query, file_context)?)
                    }
                };
                Some(PlpgsqlRowTarget {
                    statement,
                    range,
                    fields: &row.fields,
                    output,
                })
            })
            .collect()
    }

    /// The values that the function assigns to variables whose type is certain, and returns as
    /// a result of a certain scalar type, where the value's type is certain too: assignments
    /// `x := value`, the defaults of variables, the columns of [`Self::row_targets`], the items
    /// of `GET DIAGNOSTICS`, and [`Self::returns`]. Not those to an element of an array or a field of a record, nor `NULL`,
    /// which PL/pgSQL doesn't convert.
    ///
    /// Cost: [`Self::resolved`] of each such value.
    pub fn assignments(&self, file_context: &AnalysedFileContext) -> Vec<PlpgsqlAssignment> {
        let function = self.function;
        let types = self.datum_types(file_context);
        let locations = self.locations();
        let catalog = file_context.catalog();
        // The `dno` and the type of a variable whose type is certain, or of a field of a record
        // whose type is, like `r.total`.
        let typed = |varno: i32| {
            let dno = usize::try_from(varno).ok()?;
            if let Some(Datum::Recfield(field)) = &function.datums.get(dno)?.node {
                let parent = usize::try_from(field.recparentno).ok()?;
                let Some(Type::Named(record)) = types.get(parent)? else {
                    return None;
                };
                let info = catalog.type_by_id(record).found()?;
                let attribute = info
                    .attributes
                    .as_ref()?
                    .iter()
                    .find(|attribute| attribute.name == field.fieldname)?;
                return match &attribute.ty {
                    Some(Type::Named(id)) => Some((dno, id.clone())),
                    _ => None,
                };
            }
            match types.get(dno)? {
                Some(Type::Named(id)) => Some((dno, id.clone())),
                _ => None,
            }
        };
        let value = |expr: &PLpgSqlExpr| {
            let value = self.resolved(expr, file_context)?;
            let source = value.value_type()?.clone();
            (!value.is_null()).then(|| (source, value.is_constant()))
        };
        let mut assignments = Vec::new();
        for (dno, datum) in function.datums.iter().enumerate() {
            let Some(Datum::Var(var)) = &datum.node else {
                continue;
            };
            let (Some((dno, target_type)), Some((source, constant))) = (
                i32::try_from(dno).ok().and_then(typed),
                var.default_val.as_ref().and_then(value),
            ) else {
                continue;
            };
            let variable = locations.variables.get(dno);
            let range = variable.and_then(|variable| {
                let expression = variable.expressions.first()?.statement.as_ref();
                expression
                    .map(|expression| expression.range)
                    .or(variable.name)
            });
            assignments.push(PlpgsqlAssignment {
                range: range.or(Some(self.body_range())),
                target: PlpgsqlTarget::Variable(dno),
                target_type,
                source,
                constant,
            });
        }
        for (index, stmt) in function.statements().enumerate() {
            let Some(Stmt::StmtAssign(assign)) = &stmt.node else {
                continue;
            };
            let (Some((dno, target_type)), Some(expr)) = (typed(assign.varno), &assign.expr) else {
                continue;
            };
            // An element of an array, like `a[1] := 2`, has the type of the array's elements.
            if expr
                .assignment()
                .is_none_or(|(target, _)| target.contains('['))
            {
                continue;
            }
            let Some((source, constant)) = value(expr) else {
                continue;
            };
            assignments.push(PlpgsqlAssignment {
                range: self.statement_range(index),
                target: PlpgsqlTarget::Variable(dno),
                target_type,
                source,
                constant,
            });
        }
        // `GET DIAGNOSTICS` assigns the value of each item like `INTO` ([`exec_stmt_getdiag`]).
        //
        // [`exec_stmt_getdiag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2410
        for (index, stmt) in function.statements().enumerate() {
            let Some(Stmt::StmtGetdiag(getdiag)) = &stmt.node else {
                continue;
            };
            for item in &getdiag.diag_items {
                let source = item
                    .value_type_name()
                    .and_then(|name| catalog.builtin_type(name));
                let (Some((dno, target_type)), Some(source)) = (typed(item.target), source) else {
                    continue;
                };
                assignments.push(PlpgsqlAssignment {
                    range: self.statement_range(index),
                    target: PlpgsqlTarget::Variable(dno),
                    target_type,
                    source: Type::Named(source),
                    constant: false,
                });
            }
        }
        for row in self.row_targets(file_context) {
            let Some(columns) = row.output.columns() else {
                continue;
            };
            for (field, column) in row.fields.iter().zip(columns) {
                let (Some((dno, target_type)), Some(source)) = (typed(field.varno), column.ty)
                else {
                    continue;
                };
                assignments.push(PlpgsqlAssignment {
                    range: row.range,
                    target: PlpgsqlTarget::Variable(dno),
                    target_type,
                    source,
                    constant: false,
                });
            }
        }
        // PL/pgSQL casts the value of a `RETURN` to the result type when the function returns
        // ([`plpgsql_exec_function`]), and that of a `RETURN NEXT` when it runs.
        //
        // [`plpgsql_exec_function`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L754
        if let Some(ResultShape::Scalar(Some(target_type))) = self.result(file_context) {
            for returned in self.returns(file_context) {
                let source = match returned.value {
                    PlpgsqlReturnValue::Variable(dno) => {
                        let Some(Some(source)) = types.get(dno) else {
                            continue;
                        };
                        source.clone()
                    }
                    PlpgsqlReturnValue::Expression(value) => {
                        let Some(source) = value.value_type().filter(|_| !value.is_null()) else {
                            continue;
                        };
                        source.clone()
                    }
                };
                assignments.push(PlpgsqlAssignment {
                    range: self.statement_range(returned.statement),
                    target: PlpgsqlTarget::Result,
                    target_type: target_type.clone(),
                    source,
                    constant: false,
                });
            }
        }
        assignments
    }

    /// The values that the `RETURN`s of a function that isn't `SETOF` return, and those that the
    /// `RETURN NEXT`s of a `SETOF` function add. Not those of a `DO` block or a procedure, which
    /// return nothing.
    ///
    /// Cost: [`Self::resolved`] of each returned expression.
    pub fn returns(&self, file_context: &AnalysedFileContext) -> Vec<PlpgsqlReturn<'_>> {
        let function = self.function;
        if !matches!(&*self.stmt.root, NodeEnum::CreateFunctionStmt(n) if !n.is_procedure) {
            return Vec::new();
        }
        function
            .statements()
            .enumerate()
            .filter_map(|(statement, stmt)| {
                let (expr, retvarno, next) = match stmt.node.as_ref()? {
                    Stmt::StmtReturn(ret) if !function.fn_retset => {
                        (ret.expr.as_ref(), ret.retvarno, false)
                    }
                    Stmt::StmtReturnNext(ret) if function.fn_retset => {
                        (ret.expr.as_ref(), ret.retvarno, true)
                    }
                    _ => return None,
                };
                let value = match (usize::try_from(retvarno), expr) {
                    (Ok(dno), _) => PlpgsqlReturnValue::Variable(dno),
                    (Err(_), Some(expr)) => {
                        PlpgsqlReturnValue::Expression(self.resolved(expr, file_context)?)
                    }
                    (Err(_), None) => return None,
                };
                Some(PlpgsqlReturn {
                    statement,
                    next,
                    value,
                })
            })
            .collect()
    }

    /// The type of the row that the variable `dno`, declared `record`, holds at the statement
    /// `statement`: that of the row of an assignment `dno := row` before it in the same list of
    /// statements, if no statement between them assigns the record or a field of it. A variable
    /// declared `record` takes the type of the row assigned to it ([`exec_assign_value`],
    /// [`exec_move_row_from_datum`]); control reaches a statement of a list only through the
    /// statements before it. `None` for other variables, an unreachable statement, and a value
    /// that isn't a row of a certain type.
    ///
    /// Cost: O(statements of the function), to index them and to walk back from `statement` to
    /// the assignment, and [`Self::resolved`] of the assignment.
    ///
    /// [`exec_assign_value`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5185
    /// [`exec_move_row_from_datum`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7577
    pub fn record_type_at(
        &self,
        dno: usize,
        statement: usize,
        file_context: &AnalysedFileContext,
    ) -> Option<Type> {
        let datums = &self.function.datums;
        let Some(Datum::Rec(_)) = &datums.get(dno)?.node else {
            return None;
        };
        let declared = self
            .locations()
            .variables
            .get(dno)?
            .declared_type
            .as_deref()?;
        if !TypeName::parse(declared).is_some_and(|ty| ty.is_record()) {
            return None;
        }
        let flow = &self.flow().statements;
        if !flow.get(statement)?.reachable {
            return None;
        }
        let statements: Vec<&PLpgSqlStmt> = self.function.statements().collect();
        let mut current = statement;
        let assign = loop {
            current = flow.get(current)?.previous?;
            if let Some(Stmt::StmtAssign(assign)) = &statements.get(current)?.node
                && usize::try_from(assign.varno).ok() == Some(dno)
            {
                break assign;
            }
        };
        // The statements between them are those of the list and the statements nested in them.
        let assigns_record = |stmt: &&PLpgSqlStmt| {
            stmt.targets().into_iter().any(|target| {
                target == dno
                    || datums
                        .get(target)
                        .is_some_and(|datum| datum.members().contains(&dno))
            })
        };
        if statements
            .get(current + 1..statement)?
            .iter()
            .any(assigns_record)
        {
            return None;
        }
        let value = self.resolved(assign.expr.as_ref()?, file_context)?;
        let ty = value.value_type().filter(|_| !value.is_null())?;
        (type_is_rowtype(file_context.catalog(), ty) == Decision::Known(true)).then(|| ty.clone())
    }

    /// The columns of the result of the function, or of each row of a `SETOF` function, if they
    /// are certain. `None` for a `DO` block, a procedure, and a function returning `void` or a
    /// pseudo-type like `record` or `trigger`.
    pub fn result(&self, file_context: &AnalysedFileContext) -> Option<&ResultShape> {
        self.result
            .get_or_init(|| {
                let NodeEnum::CreateFunctionStmt(n) = &*self.stmt.root else {
                    return None;
                };
                if n.is_procedure {
                    return None;
                }
                let declared = DeclaredResult::of(
                    n,
                    file_context.catalog(),
                    file_context.session().search_path(),
                )?;
                match declared {
                    DeclaredResult::Value { shape, .. } => {
                        shape.map(|shape| shape.in_plpgsql(file_context.catalog()))
                    }
                    DeclaredResult::Void => None,
                }
            })
            .as_ref()
    }

    /// Whether the datum `dno` is a variable of a type that is certainly not composite.
    fn is_scalar(&self, dno: i32, file_context: &AnalysedFileContext) -> bool {
        let Some(Some(ty)) = usize::try_from(dno)
            .ok()
            .and_then(|dno| self.datum_types(file_context).get(dno))
        else {
            return false;
        };
        type_is_rowtype(file_context.catalog(), ty) == Decision::Known(false)
    }

    /// The type of each datum of the function by `dno`, where it is certain, see
    /// [`FunctionContext::plpgsql_datum_types`]. `NEW` and `OLD` of a trigger function have the
    /// row type of the table of its triggers if the catalog has it, see [`Self::trigger_row`].
    ///
    /// Cost: a type lookup per parameter and variable, [`Self::names`] and
    /// [`Self::trigger_row`], once.
    pub fn datum_types(&self, file_context: &AnalysedFileContext) -> &[Option<Type>] {
        self.datum_types.get_or_init(|| {
            let catalog = file_context.catalog();
            let search_path = file_context.session().search_path();
            let mut types = FunctionContext::plpgsql_datum_types(
                &self.stmt.root,
                self.function,
                &self.locations().variables,
                self.names(),
                catalog,
                search_path,
            );
            let row_type = self
                .trigger_row(file_context)
                .and_then(|row| row.id.clone());
            if let Some(row_type) = row_type {
                for dno in [self.function.new_varno, self.function.old_varno] {
                    if let Some(ty) = usize::try_from(dno).ok().and_then(|dno| types.get_mut(dno)) {
                        *ty = Some(Type::Named(row_type.clone()));
                    }
                }
            }
            types
        })
    }

    /// The transition tables of the triggers that run this trigger function, to resolve the
    /// statements of its body with, see [`AnalysedFileContext::transition_tables`]. `None` for a
    /// function that isn't a trigger function for `INSERT`, `UPDATE` and `DELETE`, and if they
    /// aren't known.
    ///
    /// Cost: [`AnalysedFileContext::transition_tables`], once.
    pub fn transition_tables(
        &self,
        file_context: &AnalysedFileContext,
    ) -> Option<&[TransitionTable]> {
        self.transition_tables
            .get_or_init(|| file_context.transition_tables(self.dml_trigger_name()?))
            .as_deref()
    }

    /// The table that the triggers that run this trigger function are on, if it is one for all
    /// of them and each fires for each row, see [`AnalysedFileContext::trigger_relation`].
    /// `None` for a function that isn't a trigger function for `INSERT`, `UPDATE` and `DELETE`.
    ///
    /// Cost: [`AnalysedFileContext::trigger_relation`].
    pub fn trigger_relation(&self, file_context: &AnalysedFileContext) -> Option<RelationInfo> {
        file_context.trigger_relation(self.dml_trigger_name()?, self.relid())
    }

    /// The table of the triggers that plpgsql_check's in-comment option `relid` gives, see
    /// [`PlpgsqlNames::relid`].
    fn relid(&self) -> Option<&[String]> {
        self.names()?.relid.as_deref()
    }

    /// The name of this function if it is a trigger function for `INSERT`, `UPDATE` and
    /// `DELETE`.
    fn dml_trigger_name(&self) -> Option<&str> {
        if self.function.fn_is_trigger() != PLpgSqlTrigtype::PlpgsqlDmlTrigger {
            return None;
        }
        let NodeEnum::CreateFunctionStmt(create) = &*self.stmt.root else {
            return None;
        };
        Some(QualifiedName::of(&create.funcname)?.name)
    }
}
