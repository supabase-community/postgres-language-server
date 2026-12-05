//! The statements of a file, as the walk visits them.

use std::sync::Arc;

use pgls_query::NodeEnum;
use pgls_query::protobuf::PLpgSqlFunction;
use pgls_query_ext::function_body::{EmbeddedStatement, Language, OffsetMap};
use pgls_resolve::FunctionContext;
use pgls_text_size::{TextRange, TextSize};

#[derive(Debug)]
pub struct AnalysableStatement {
    /// Shared with the workspace's cache of parsed statements, so that analysing a file doesn't
    /// copy every statement's tree.
    pub root: Arc<pgls_query::NodeEnum>,
    pub range: TextRange,
    /// The statement text, used for precise spans of typecheck findings.
    pub sql: Option<String>,
    /// Set when the statement is the body of a SQL function. Body statements are analysed, but
    /// they don't change the catalog or the session.
    pub function: Option<FunctionContext>,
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
    /// The PL/pgSQL function that the statement creates, or the `DO` block it is, when the
    /// caller parsed it already, see [`Self::plpgsql_function`].
    pub plpgsql: Option<Arc<PLpgSqlFunction>>,
}

impl AnalysableStatement {
    pub fn new(root: impl Into<Arc<pgls_query::NodeEnum>>, range: TextRange) -> Self {
        Self {
            root: root.into(),
            range,
            sql: None,
            function: None,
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
            ..Self::new(root, embedded.range + parent_start).with_sql(embedded.sql.as_str())
        }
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

    pub fn with_plpgsql(mut self, plpgsql: Option<Arc<PLpgSqlFunction>>) -> Self {
        self.plpgsql = plpgsql;
        self
    }

    /// The PL/pgSQL function that the statement creates (`CREATE FUNCTION` or
    /// `CREATE PROCEDURE`), or the PL/pgSQL `DO` block it is: [`Self::plpgsql`], or else the
    /// statement's text parsed with libpg_query's PL/pgSQL parser. `None` for other statements,
    /// without the text, and where the body doesn't compile.
    ///
    /// Cost: a parse of the statement, unless the caller passed the tree.
    pub fn plpgsql_function(&self) -> Option<Arc<PLpgSqlFunction>> {
        let is_plpgsql = match &*self.root {
            NodeEnum::CreateFunctionStmt(create_fn) => {
                Language::of(create_fn) == Some(Language::PlPgSql)
            }
            NodeEnum::DoStmt(do_stmt) => Language::of_do(do_stmt) == Language::PlPgSql,
            _ => false,
        };
        if !is_plpgsql {
            return None;
        }
        if let Some(function) = &self.plpgsql {
            return Some(Arc::clone(function));
        }
        let parsed = pgls_query::parse_plpgsql(self.sql.as_deref()?).ok()?;
        parsed.into_functions().pop().map(Arc::new)
    }
}

/// A top-level statement that doesn't parse, e.g. because it uses syntax of a newer Postgres.
#[derive(Debug, Clone)]
pub struct UnparsableStatement {
    pub range: TextRange,
    pub sql: String,
}
