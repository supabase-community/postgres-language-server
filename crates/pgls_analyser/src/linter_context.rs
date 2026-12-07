use std::cell::OnceCell;

use pgls_analyse::{GroupCategory, RuleCategory, RuleGroup, RuleMetadata};
use pgls_catalog::TypeKind;
use pgls_catalog::typing::{Decision, Type, base_type};
use pgls_catalog::{Catalog, Session};
use pgls_query::NodeEnum;
use pgls_resolve::{
    Finding, FunctionContext, PlpgsqlNames, PlpgsqlScopes, PlpgsqlUsage, QueryOutput, Resolution,
    ResolveParams, SearchPathLookup,
};
use rustc_hash::FxHashMap;

use pgls_query::Identifier;
use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlFunction, PLpgSqlRowField, PLpgSqlStmt, RangeVar, ScanToken, SelectStmt,
    Token, p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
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
        self.file_context
    }

    /// The text of the current statement, if the caller provided it.
    pub fn sql(&self) -> Option<&str> {
        self.statement.stmt.sql.as_deref()
    }

    /// The catalog as it is before the current statement: the database snapshot plus the
    /// changes made by the statements before it.
    pub fn catalog(&self) -> &Catalog {
        self.file_context.catalog()
    }

    /// The session state (search path, transaction, locks, timeouts) before the current
    /// statement.
    pub fn session(&self) -> &Session {
        self.file_context.session()
    }

    /// Whether the relation was created earlier in the current transaction. Other transactions
    /// can't see it until the transaction commits, so its locks, scans and rewrites block no
    /// one. A relation that an earlier transaction created and committed isn't new. The name is
    /// resolved with the catalog, see [`Session::has_created_relation`].
    pub fn is_new_relation(&self, relation: &RangeVar) -> bool {
        self.session()
            .has_created_relation(relation, self.catalog())
    }

    /// Name resolution of the current statement against the catalog.
    ///
    /// Returns `None` without a database snapshot: typecheck rules only run with a database
    /// connection. The resolution is computed once per statement and shared by all rules.
    pub fn resolution(&self) -> Option<&Resolution> {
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
        self.statement.lookups(self.file_context)
    }

    /// The output of the current statement's query, see [`Resolution::output`]. Unlike
    /// [`Self::resolution`], also without a database snapshot, where the catalog knows the
    /// objects that the file creates. The statement is resolved on the first call.
    pub fn output(&self) -> Option<&QueryOutput> {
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

    /// Whether the current statement runs in a transaction block. A statement in a function body
    /// runs in the transaction of the statement that calls the function. Otherwise, see
    /// [`AnalysedFileContext::in_transaction`].
    pub fn in_transaction(&self) -> bool {
        self.statement.stmt.function.is_some() || self.file_context.in_transaction()
    }

    /// Whether [`Self::in_transaction`] is known, rather than assumed because we don't know how
    /// the migration tool runs the file.
    pub fn knows_transaction(&self) -> bool {
        self.statement.stmt.function.is_some() || self.session().in_transaction().is_some()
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

    /// Sets the parse tree of the PL/pgSQL function that the statement creates or is, see
    /// [`AnalysableStatement::plpgsql_function`].
    pub fn with_plpgsql(mut self, function: Option<&'a PLpgSqlFunction>) -> Self {
        self.plpgsql = function.map(|function| PlpgsqlFunctionContext::new(self.stmt, function));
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

/// A PL/pgSQL function or `DO` block that the rules over whole functions run on, see
/// [`RuleScope::PlpgsqlFunction`](crate::RuleScope::PlpgsqlFunction). The analyses are
/// computed on the first call and shared by the rules.
///
/// The ranges are relative to the statement, like the spans of diagnostics.
pub struct PlpgsqlFunctionContext<'a> {
    stmt: &'a AnalysableStatement,
    function: &'a PLpgSqlFunction,
    body: OnceCell<Option<PlpgsqlBody<'a>>>,
    locations: OnceCell<Option<PlpgsqlLocations<'a>>>,
    flow: OnceCell<PlpgsqlFlow>,
    queries: OnceCell<Vec<Option<pgls_query::NodeEnum>>>,
    scopes: OnceCell<Option<PlpgsqlScopes<'a>>>,
    selects: OnceCell<Vec<Option<SelectStmt>>>,
    usage: OnceCell<PlpgsqlUsage>,
    /// The index of each expression in [`Self::expressions`], by its address.
    expression_indices: OnceCell<FxHashMap<*const PLpgSqlExpr, usize>>,
    /// Each expression of [`Self::expressions`], resolved on first use, see [`Self::resolved`].
    resolved: OnceCell<Vec<OnceCell<Option<ResolvedExpression>>>>,
    datum_types: OnceCell<Vec<Option<Type>>>,
}

/// A statement of a PL/pgSQL function that assigns the rows of a query to a list of variables,
/// see [`PlpgsqlFunctionContext::row_targets`].
pub struct PlpgsqlRowTarget<'a> {
    /// The index of the statement in [`PLpgSqlFunction::statements`].
    pub statement: usize,
    /// The variables, in order.
    pub fields: &'a [PLpgSqlRowField],
    /// What the query returns.
    pub output: &'a QueryOutput,
}

/// A value that a PL/pgSQL function assigns to a variable, see
/// [`PlpgsqlFunctionContext::assignments`].
pub struct PlpgsqlAssignment {
    /// Where the assignment is: its statement, or the variable's default.
    pub range: Option<TextRange>,
    /// The `dno` of the variable, whose type is in [`PlpgsqlFunctionContext::datum_types`].
    pub target: usize,
    /// The type of the value.
    pub source: Type,
    /// Whether the value is a constant, whose cast the planner folds, see
    /// [`ResolvedExpression::is_constant`]. The columns of a query are cast when the statement
    /// runs.
    pub constant: bool,
}

/// An expression of a PL/pgSQL function, parsed and resolved, see
/// [`PlpgsqlFunctionContext::resolved`].
pub struct ResolvedExpression {
    /// The statement that Postgres parses the expression as, see [`PLpgSqlExpr::statement`].
    pub statement: NodeEnum,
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
        let NodeEnum::SelectStmt(select) = &self.statement else {
            return false;
        };
        let [target] = select.target_list.as_slice() else {
            return false;
        };
        let Some(NodeEnum::ResTarget(target)) = &target.node else {
            return false;
        };
        let mut value = target.val.as_deref().and_then(|val| val.node.as_ref());
        if let Some(NodeEnum::TypeCast(cast)) = value {
            value = cast.arg.as_deref().and_then(|arg| arg.node.as_ref());
        }
        matches!(value, Some(NodeEnum::AConst(_)))
    }
}

impl<'a> PlpgsqlFunctionContext<'a> {
    /// The function `function` that `stmt` creates or is, before any analysis.
    pub(crate) fn new(stmt: &'a AnalysableStatement, function: &'a PLpgSqlFunction) -> Self {
        Self {
            stmt,
            function,
            body: OnceCell::new(),
            locations: OnceCell::new(),
            flow: OnceCell::new(),
            queries: OnceCell::new(),
            scopes: OnceCell::new(),
            selects: OnceCell::new(),
            usage: OnceCell::new(),
            expression_indices: OnceCell::new(),
            resolved: OnceCell::new(),
            datum_types: OnceCell::new(),
        }
    }

    /// libpg_query's parse tree of the function, see [`pgls_query::parse_plpgsql`].
    pub fn function(&self) -> &'a PLpgSqlFunction {
        self.function
    }

    /// The body in the text of the statement. `None` without the text, or where it can't be
    /// found or scanned, see [`PlpgsqlBody::of`].
    pub fn body(&self) -> Option<&PlpgsqlBody<'a>> {
        self.body
            .get_or_init(|| PlpgsqlBody::of(&self.stmt.root, self.stmt.sql.as_deref()?))
            .as_ref()
    }

    /// Where the body is in the statement: where a rule reports what has no location of its own.
    pub fn body_range(&self) -> Option<TextRange> {
        self.body().map(PlpgsqlBody::range)
    }

    /// Where the statements, expressions and variables of the function are in the statement,
    /// see [`PlpgsqlBody::locate`]. Its statements are in the order of
    /// [`PLpgSqlFunction::statements`].
    ///
    /// Cost: O(body), once.
    pub fn locations(&self) -> Option<&PlpgsqlLocations<'a>> {
        self.locations
            .get_or_init(|| Some(self.body()?.locate(self.function)))
            .as_ref()
    }

    /// Where the statement at `index` of [`PLpgSqlFunction::statements`] is, or else the body:
    /// where a rule reports a finding on the statement.
    pub fn statement_range(&self, index: usize) -> Option<TextRange> {
        self.locations()
            .and_then(|locations| locations.statements.get(index)?.range)
            .or_else(|| self.body_range())
    }

    /// Where control can go in the function, see [`PlpgsqlFlow`]. Its statements are in the order
    /// of [`PLpgSqlFunction::statements`].
    ///
    /// Cost: O(statements), once.
    pub fn flow(&self) -> &PlpgsqlFlow {
        self.flow.get_or_init(|| PlpgsqlFlow::of(self.function))
    }

    /// The SQL statement that each statement of the function runs, parsed: see
    /// [`PLpgSqlStmt::query`](pgls_query::protobuf::PLpgSqlStmt::query). `None` for the statements that run none and where it doesn't
    /// parse. In the order of [`PLpgSqlFunction::statements`].
    ///
    /// Cost: a parse of each such statement, once.
    pub fn queries(&self) -> &[Option<pgls_query::NodeEnum>] {
        self.queries.get_or_init(|| {
            self.function
                .statements()
                .map(|stmt| {
                    let query = stmt.query()?;
                    pgls_query::parse(&query.query).ok()?.into_root()
                })
                .collect()
        })
    }

    /// The `SELECT` that Postgres parses each expression of the function as, see
    /// [`PLpgSqlExpr::select`], in the order of [`PLpgSqlFunction::expressions`]. `None` for the
    /// SQL statements, the arguments of cursors, which PL/pgSQL writes as a select list (see
    /// [`PLpgSqlStmt::cursor_arguments`]), and what doesn't parse.
    ///
    /// Cost: a parse of each expression, once.
    pub fn selects(&self) -> &[Option<SelectStmt>] {
        self.selects.get_or_init(|| {
            let arguments: Vec<&PLpgSqlExpr> = self
                .function
                .statements()
                .filter_map(PLpgSqlStmt::cursor_arguments)
                .collect();
            self.function
                .expressions()
                .map(|expr| {
                    let is_arguments = arguments.iter().any(|args| std::ptr::eq(*args, expr));
                    if expr.is_statement() || is_arguments {
                        return None;
                    }
                    expr.select()
                })
                .collect()
        })
    }

    /// Where `expr`, an expression of the function, is in the statement, see
    /// [`PlpgsqlLocations::expression`], or the body where it wasn't found.
    pub fn expression_range(&self, expr: &PLpgSqlExpr) -> Option<TextRange> {
        self.locations()
            .and_then(|locations| locations.expression(expr))
            .map(|statement| statement.range)
            .or_else(|| self.body_range())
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
            .get_or_init(|| PlpgsqlNames::of(&self.stmt.root, self.function, &[]))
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
            .and_then(|locations| locations.variables.get(dno)?.name)
            .or_else(|| self.body_range())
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
        name_range().or_else(|| self.body_range())
    }

    /// `expr`, an expression of the function, parsed and resolved against the catalog before
    /// the statement, with the names in scope at it. `None` where it doesn't parse, and if the
    /// function's parameters can't be read.
    ///
    /// Cost: a parse and a resolution of the expression, once.
    pub fn resolved(
        &self,
        expr: &PLpgSqlExpr,
        file_context: &AnalysedFileContext,
    ) -> Option<&ResolvedExpression> {
        let expressions = self.expressions();
        let index = *self
            .expression_indices
            .get_or_init(|| {
                expressions
                    .iter()
                    .enumerate()
                    .map(|(index, (expr, _))| (std::ptr::from_ref(*expr), index))
                    .collect()
            })
            .get(&std::ptr::from_ref(expr))?;
        self.resolved
            .get_or_init(|| expressions.iter().map(|_| OnceCell::new()).collect())
            .get(index)?
            .get_or_init(|| {
                let (expr, function) = expressions.get(index)?;
                let statement = expr.statement()?;
                let output = pgls_resolve::resolve(ResolveParams {
                    stmt: &statement,
                    catalog: file_context.catalog(),
                    search_path: file_context.session().search_path(),
                    function: Some(function),
                    sql: None,
                    collect_references: false,
                    collect_lookups: false,
                })
                .output;
                Some(ResolvedExpression { statement, output })
            })
            .as_ref()
    }

    /// The statements that assign the rows of a query to a list of variables: `INTO` of a SQL
    /// statement and the targets of a `FOR` loop over a query. A single record target takes the
    /// whole row, and isn't one.
    ///
    /// Cost: [`Self::resolved`] of the query of each such statement.
    pub fn row_targets(&self, file_context: &AnalysedFileContext) -> Vec<PlpgsqlRowTarget<'_>> {
        let function = self.function;
        function
            .statements()
            .enumerate()
            .filter_map(|(statement, stmt)| {
                let (target, query) = match stmt.node.as_ref()? {
                    Stmt::StmtExecsql(execsql) if execsql.into => {
                        (execsql.target_dno, execsql.sqlstmt.as_ref()?)
                    }
                    Stmt::StmtFors(fors) => (fors.var_dno, fors.query.as_ref()?),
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
                let output = self.resolved(query, file_context)?.output.as_ref()?;
                Some(PlpgsqlRowTarget {
                    statement,
                    fields: &row.fields,
                    output,
                })
            })
            .collect()
    }

    /// The values that the function assigns to variables whose type is certain, where the
    /// value's type is certain too: assignments `x := value`, the defaults of variables, and the
    /// columns of [`Self::row_targets`]. Not those to an element of an array or a field of a
    /// record.
    ///
    /// Cost: [`Self::resolved`] of each such value.
    pub fn assignments(&self, file_context: &AnalysedFileContext) -> Vec<PlpgsqlAssignment> {
        let function = self.function;
        let types = self.datum_types(file_context);
        let locations = self.locations();
        // The `dno` of a variable whose type is certain.
        let typed = |varno: i32| {
            let dno = usize::try_from(varno).ok()?;
            types.get(dno)?.as_ref().map(|_| dno)
        };
        let mut assignments = Vec::new();
        for (dno, datum) in function.datums.iter().enumerate() {
            let Some(Datum::Var(var)) = &datum.node else {
                continue;
            };
            let Some(default) = &var.default_val else {
                continue;
            };
            let Some(target) = i32::try_from(dno).ok().and_then(typed) else {
                continue;
            };
            let Some(value) = self.resolved(default, file_context) else {
                continue;
            };
            let Some(source) = value.value_type().cloned() else {
                continue;
            };
            let variable = locations.and_then(|locations| locations.variables.get(dno));
            let range = variable.and_then(|variable| {
                let expression = variable.expressions.first()?.statement.as_ref();
                expression
                    .map(|expression| expression.range)
                    .or(variable.name)
            });
            assignments.push(PlpgsqlAssignment {
                range: range.or_else(|| self.body_range()),
                target,
                source,
                constant: value.is_constant(),
            });
        }
        for (index, stmt) in function.statements().enumerate() {
            let Some(Stmt::StmtAssign(assign)) = &stmt.node else {
                continue;
            };
            let (Some(target), Some(expr)) = (typed(assign.varno), &assign.expr) else {
                continue;
            };
            // An element of an array, like `a[1] := 2`, has the type of the array's elements.
            if expr
                .assignment()
                .is_none_or(|(target, _)| target.contains('['))
            {
                continue;
            }
            let Some(value) = self.resolved(expr, file_context) else {
                continue;
            };
            let Some(source) = value.value_type().cloned() else {
                continue;
            };
            assignments.push(PlpgsqlAssignment {
                range: self.statement_range(index),
                target,
                source,
                constant: value.is_constant(),
            });
        }
        for row in self.row_targets(file_context) {
            let Some(columns) = row.output.columns() else {
                continue;
            };
            for (field, column) in row.fields.iter().zip(columns) {
                let (Some(target), Some(source)) = (typed(field.varno), column.ty) else {
                    continue;
                };
                assignments.push(PlpgsqlAssignment {
                    range: self.statement_range(row.statement),
                    target,
                    source,
                    constant: false,
                });
            }
        }
        assignments
    }

    /// Whether the datum `dno` is a variable of a type that is certainly not composite.
    fn is_scalar(&self, dno: i32, file_context: &AnalysedFileContext) -> bool {
        let catalog = file_context.catalog();
        let Some(Some(Type::Named(id))) = usize::try_from(dno)
            .ok()
            .and_then(|dno| self.datum_types(file_context).get(dno))
        else {
            return false;
        };
        let Decision::Known(base) = base_type(catalog, id) else {
            return false;
        };
        catalog
            .type_by_id(&base)
            .found()
            .is_some_and(|info| info.kind.is_some_and(|kind| kind != TypeKind::Composite))
    }

    /// The type of each datum of the function by `dno`, where it is certain, see
    /// [`FunctionContext::plpgsql_datum_types`].
    ///
    /// Cost: a type lookup per parameter and variable, once.
    pub fn datum_types(&self, file_context: &AnalysedFileContext) -> &[Option<Type>] {
        self.datum_types.get_or_init(|| {
            FunctionContext::plpgsql_datum_types(
                &self.stmt.root,
                self.function,
                file_context.catalog(),
                file_context.session().search_path(),
            )
        })
    }
}
