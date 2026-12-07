use std::cell::OnceCell;

use pgls_analyse::{GroupCategory, RuleCategory, RuleGroup, RuleMetadata};
use pgls_catalog::{Catalog, Session};
use pgls_resolve::{
    Finding, FunctionContext, PlpgsqlNames, PlpgsqlScopes, PlpgsqlUsage, QueryOutput, Resolution,
    SearchPathLookup,
};

use pgls_query::Identifier;
use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, RangeVar, ScanToken, SelectStmt, Token,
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
    /// it is.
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
}
