//! The statements of a file, as the walk visits them.

use std::sync::Arc;

use pgls_query_ext::function_body::{EmbeddedKind, EmbeddedStatement, Language, OffsetMap};
use pgls_query_ext::plpgsql_body::PlpgsqlBody;
use pgls_resolve::FunctionContext;
use pgls_text_size::{TextRange, TextSize};

#[derive(Debug, Clone)]
pub struct AnalysableStatement {
    /// Shared with the workspace's cache of parsed statements, so that analysing a file doesn't
    /// copy every statement's tree.
    pub root: Arc<pgls_query::NodeEnum>,
    pub range: TextRange,
    /// The statement text, used for precise spans of typecheck findings.
    pub sql: Option<String>,
    /// Set when the statement is in the body of a SQL or PL/pgSQL function, see
    /// [`Self::is_plpgsql`]. Body statements are analysed, but they don't change the catalog of
    /// the file or the session.
    pub function: Option<FunctionContext>,
    /// What the statement is in the statement that contains it, like an expression of a PL/pgSQL
    /// body. `None` for a top-level statement.
    pub kind: Option<EmbeddedKind>,
    /// Set when identifiers of the statement are client-side parameters, like psql's
    /// `:schema.table`. The parsed names are placeholders, so the statement isn't typechecked.
    pub has_identifier_parameters: bool,
    /// Set when values of the statement are only known when it runs, like a goose `ENVSUB`
    /// expansion in a string literal. The statement isn't typechecked, but unlike identifier
    /// parameters, it still changes the catalog, so the statements after it are typechecked.
    pub has_unknown_values: bool,
    /// Where the text of the statement is in the file, when it is embedded in another statement
    /// and its text is not the source text, like a function body with escaped quotes.
    pub offsets: OffsetMap,
    /// The body of the PL/pgSQL function that the statement creates, or of the `DO` block it
    /// is, compiled, when the caller read it already, like the workspace's cache: see
    /// [`Self::plpgsql_body`].
    pub plpgsql: Option<Arc<PlpgsqlBody>>,
}

impl AnalysableStatement {
    pub fn new(root: impl Into<Arc<pgls_query::NodeEnum>>, range: TextRange) -> Self {
        Self {
            root: root.into(),
            range,
            sql: None,
            function: None,
            kind: None,
            has_identifier_parameters: false,
            has_unknown_values: false,
            offsets: OffsetMap::default(),
            plpgsql: None,
        }
    }

    /// The statement `embedded`, like a statement of a SQL function body, in the statement that
    /// starts at `parent_start` in the file. `root` is the parsed `embedded.sql`.
    pub fn embedded(
        root: impl Into<Arc<pgls_query::NodeEnum>>,
        parent_start: TextSize,
        embedded: &EmbeddedStatement,
    ) -> Self {
        Self {
            offsets: embedded.offsets.clone(),
            kind: Some(embedded.kind),
            ..Self::new(root, embedded.range + parent_start).with_sql(embedded.sql.as_str())
        }
    }

    /// Whether the statement is a statement or an expression of a PL/pgSQL body, which sees the
    /// function's variables.
    pub fn is_plpgsql(&self) -> bool {
        self.function
            .as_ref()
            .is_some_and(|function| function.plpgsql.is_some())
    }

    /// The range in the file of `range` in the statement text.
    pub fn document_range(&self, range: TextRange) -> TextRange {
        self.offsets.range_to_source(range) + self.range.start()
    }

    /// The offset in the file of `offset` in the statement text.
    pub fn document_offset(&self, offset: TextSize) -> TextSize {
        self.offsets.to_source(offset) + self.range.start()
    }

    /// The offset in the statement text of `offset` in the file, which is in the statement's
    /// range.
    pub fn statement_offset(&self, offset: TextSize) -> TextSize {
        debug_assert!(self.range.contains_inclusive(offset));
        self.offsets
            .to_statement(offset.checked_sub(self.range.start()).unwrap_or_default())
    }

    pub fn with_sql(mut self, sql: impl Into<String>) -> Self {
        self.sql = Some(sql.into());
        self
    }

    pub fn with_function(mut self, function: Option<FunctionContext>) -> Self {
        self.function = function;
        self
    }

    pub fn with_identifier_parameters(mut self, has_identifier_parameters: bool) -> Self {
        self.has_identifier_parameters = has_identifier_parameters;
        self
    }

    pub fn with_unknown_values(mut self, has_unknown_values: bool) -> Self {
        self.has_unknown_values = has_unknown_values;
        self
    }

    pub fn with_plpgsql(mut self, plpgsql: Option<Arc<PlpgsqlBody>>) -> Self {
        self.plpgsql = plpgsql;
        self
    }

    /// The body of the PL/pgSQL function that the statement creates (`CREATE FUNCTION` or
    /// `CREATE PROCEDURE`), or of the PL/pgSQL `DO` block it is, with what libpg_query compiles
    /// of it: [`Self::plpgsql`], or else read from the statement's text, see
    /// [`PlpgsqlBody::of`]. `None` for other statements, without the text, and where the body
    /// isn't found.
    ///
    /// Cost: a scan, a split of the body and a compilation of the statement, unless the caller
    /// passed the body.
    pub fn plpgsql_body(&self) -> Option<Arc<PlpgsqlBody>> {
        if Language::of_statement(&self.root) != Some(Language::PlPgSql) {
            return None;
        }
        if let Some(body) = &self.plpgsql {
            return Some(Arc::clone(body));
        }
        PlpgsqlBody::of(&self.root, self.sql.as_deref()?).map(Arc::new)
    }

    /// The statements of the function body in `self` among `stmts`, the statements of a file in
    /// the order of their start, where the statements of a body follow the statement they are
    /// in, like the workspace and the tests pass them: those after `self` in its range with a
    /// function context. Empty if `self` isn't one of `stmts`.
    ///
    /// Cost: a binary search over `stmts`, and a step per statement of the body.
    pub fn body_statements<'s>(
        &self,
        stmts: &'s [AnalysableStatement],
    ) -> &'s [AnalysableStatement] {
        let index = stmts.partition_point(|stmt| stmt.range.start() < self.range.start());
        if !stmts
            .get(index)
            .is_some_and(|stmt| std::ptr::eq(stmt, self))
        {
            return &[];
        }
        let body = stmts.get(index + 1..).unwrap_or_default();
        let len = body
            .iter()
            .take_while(|stmt| stmt.function.is_some() && self.range.contains_range(stmt.range))
            .count();
        body.get(..len).unwrap_or_default()
    }
}

#[cfg(any(test, feature = "testing"))]
impl AnalysableStatement {
    /// The statements of the body of the function that `root` creates, or of the `DO` block it
    /// is, whose text `sql` is at `range` in the file, like the workspace analyses them: those of
    /// a SQL body with the function's parameters in scope, and the statements and expressions of
    /// a PL/pgSQL body with the names in scope at each, see
    /// [`FunctionContext::plpgsql_statements`]. Statements that don't parse are left out, and so
    /// is a PL/pgSQL body that doesn't compile.
    pub fn function_body(
        root: &pgls_query::NodeEnum,
        sql: &str,
        range: TextRange,
    ) -> Vec<AnalysableStatement> {
        let embedded = match (root, Language::of_statement(root)) {
            (_, Some(Language::PlPgSql)) => {
                let Some(body) = PlpgsqlBody::of(root, sql) else {
                    return Vec::new();
                };
                FunctionContext::plpgsql_statements(root, &body)
                    .into_iter()
                    .filter(|(_, function)| function.is_some())
                    .collect()
            }
            (pgls_query::NodeEnum::CreateFunctionStmt(create_fn), _) => {
                let function = FunctionContext::from_create_function(create_fn);
                pgls_query_ext::function_body::sql_function_body(root, sql)
                    .into_iter()
                    .map(|statement| (statement, function.clone()))
                    .collect::<Vec<_>>()
            }
            _ => return Vec::new(),
        };
        embedded
            .into_iter()
            .filter_map(|(statement, function)| {
                let root = pgls_query::parse(&statement.sql).ok()?.into_root()?;
                Some(
                    AnalysableStatement::embedded(root, range.start(), &statement)
                        .with_function(function),
                )
            })
            .collect()
    }
}

/// A top-level statement that doesn't parse, e.g. because it uses syntax of a newer Postgres.
#[derive(Debug, Clone)]
pub struct UnparsableStatement {
    pub range: TextRange,
    pub sql: String,
}
