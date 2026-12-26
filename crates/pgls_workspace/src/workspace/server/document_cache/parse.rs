use std::{num::NonZeroU32, sync::Arc};

use parking_lot::Mutex;
use pgls_lexer::convert_to_positional_params_with_metadata;
use pgls_query_ext::{
    diagnostics::*,
    function_body::{EmbeddedStatement, Language, sql_function_body},
    plpgsql_body::PlpgsqlBody,
};
use pgls_resolve::FunctionContext;
use rustc_hash::FxHashMap;

use crate::workspace::StatementId;

/// The tree of a statement, or why it doesn't parse.
pub(crate) type ParseResult = Result<Arc<pgls_query::NodeEnum>, SyntaxDiagnostic>;

/// What the scan of a statement's text for client-side parameters, before it is parsed, found
/// that the analysis reads, see [`PgQueryStore::get_or_cache_parameters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ParameterScan {
    /// Identifiers of the statement are parameters, like psql's `:schema.table`, see
    /// `AnalysableStatement::has_identifier_parameters`.
    pub(crate) identifier_parameters: bool,
    /// Values of the statement are only known when it runs: psql fills in the string of a
    /// `:'name'`, and a placeholder after a type name, like psql's `at :x` or Go's `at %s`, is
    /// what the host writes there, not the typed literal that libpg_query reads.
    pub(crate) unknown_values: bool,
}

/// The parse result of a statement, with what the scan before it found.
struct Parsed {
    result: Arc<ParseResult>,
    parameters: ParameterScan,
    /// The style that the statement is already formatted in, see
    /// [`PgQueryStore::mark_formatted`]. It fits in the padding, so an entry isn't larger with it.
    formatted_in: Option<StyleId>,
}

/// A formatter style of a document, see [`DocumentCache::format_style`].
///
/// [`DocumentCache::format_style`]: super::DocumentCache::format_style
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StyleId(NonZeroU32);

impl StyleId {
    pub(super) const FIRST: Self = Self(NonZeroU32::MIN);

    pub(super) fn next(self) -> Self {
        Self(self.0.checked_add(1).unwrap_or(NonZeroU32::MIN))
    }
}

/// A statement embedded in a top-level statement, with the context of the function whose body
/// it is in: its parameters, and in a PL/pgSQL body the names in scope at it. `None` where the
/// function can't be read, see [`FunctionContext::from_create_function`] and
/// [`FunctionContext::plpgsql_statements`].
pub(crate) type Embedded = (EmbeddedStatement, Option<Arc<FunctionContext>>);

/// The parse results of the statements of a document. They are kept until the statement is
/// no longer in the document, see [`PgQueryStore::remove`].
pub(super) struct PgQueryStore {
    /// The tree is in an `Arc` of its own, so that the analyser can share it.
    ast_db: Mutex<FxHashMap<StatementId, Parsed>>,
    /// The body of each PL/pgSQL function and `DO` block, split and compiled once, which the
    /// features, the walk and the analyser share. `None` where the body can't be found, see [`PlpgsqlBody::of`].
    plpgsql_db: Mutex<FxHashMap<StatementId, Option<Arc<PlpgsqlBody>>>>,
    /// The statements embedded in each top-level statement, like those of a SQL function body.
    embedded_db: Mutex<FxHashMap<StatementId, Arc<[Embedded]>>>,
}

/// The results that [`PgQueryStore::take`] took out of a store, for the caller to drop.
#[derive(Default)]
pub(super) struct ParseEntries {
    ast_db: FxHashMap<StatementId, Parsed>,
    plpgsql_db: FxHashMap<StatementId, Option<Arc<PlpgsqlBody>>>,
    embedded_db: FxHashMap<StatementId, Arc<[Embedded]>>,
}

impl ParseEntries {
    pub(super) fn is_empty(&self) -> bool {
        self.ast_db.is_empty() && self.plpgsql_db.is_empty() && self.embedded_db.is_empty()
    }
}

impl PgQueryStore {
    pub(super) fn new() -> PgQueryStore {
        PgQueryStore {
            ast_db: Mutex::default(),
            plpgsql_db: Mutex::default(),
            embedded_db: Mutex::default(),
        }
    }

    /// The number of statements embedded in `statement`, if they are cached.
    pub(super) fn cached_embedded_len(&self, statement: &StatementId) -> Option<usize> {
        self.embedded_db
            .lock()
            .get(statement)
            .map(|embedded| embedded.len())
    }

    /// The number of statements with a cached parse result.
    pub(super) fn len(&self) -> usize {
        self.ast_db.lock().len()
    }

    /// Takes every cached result out, with the memory of the maps, for the caller to drop.
    pub(super) fn take(&self) -> ParseEntries {
        ParseEntries {
            ast_db: std::mem::take(&mut *self.ast_db.lock()),
            plpgsql_db: std::mem::take(&mut *self.plpgsql_db.lock()),
            embedded_db: std::mem::take(&mut *self.embedded_db.lock()),
        }
    }

    /// Drops the results of the top-level statement `statement` and of its embedded statements.
    /// Returns the ids of the embedded statements, which are cached only if those of
    /// `statement` are.
    pub(super) fn remove(&self, statement: &StatementId) -> Vec<StatementId> {
        debug_assert!(statement.is_root());
        let embedded: Vec<StatementId> = self
            .embedded_db
            .lock()
            .remove(statement)
            .iter()
            .flat_map(|embedded| embedded.iter())
            .map(|(embedded, _)| statement.create_child(&embedded.sql))
            .collect();
        let mut asts = self.ast_db.lock();
        let mut plpgsql = self.plpgsql_db.lock();
        for id in embedded.iter().chain([statement]) {
            asts.remove(id);
            plpgsql.remove(id);
        }
        embedded
    }

    /// Shrinks the maps that are less than a quarter full, see [`shrink`].
    pub(super) fn shrink(&self) {
        shrink(&mut self.ast_db.lock());
        shrink(&mut self.plpgsql_db.lock());
        shrink(&mut self.embedded_db.lock());
    }

    /// The number of entries that the maps have room for.
    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.ast_db.lock().capacity()
            + self.plpgsql_db.lock().capacity()
            + self.embedded_db.lock().capacity()
    }

    /// The statements embedded in the top-level statement `statement`, in order, with the
    /// context of their function: the statements of the body of a SQL function, or the
    /// statements and expressions of the PL/pgSQL body of a function or `DO` block, see
    /// [`FunctionContext::plpgsql_statements`]. Empty if it doesn't parse. They are only cached
    /// if `may_insert` returns `true`, see [`get_or_cache_ast`](Self::get_or_cache_ast).
    ///
    /// Cost: O(body) for a PL/pgSQL function or `DO` block, on top of parsing it, and the scopes
    /// of its expressions, once per text of the statement.
    pub(super) fn get_or_cache_embedded(
        &self,
        statement: &StatementId,
        may_insert: impl Fn() -> bool,
    ) -> Arc<[Embedded]> {
        debug_assert!(statement.is_root());
        if let Some(existing) = self.embedded_db.lock().get(statement) {
            return Arc::clone(existing);
        }
        let sql = statement.content();
        let embedded: Arc<[Embedded]> = match self.get_or_cache_ast(statement, &may_insert).as_ref()
        {
            // A PL/pgSQL function or `DO` block, which is an anonymous function without
            // parameters.
            Ok(ast) => match self.get_or_cache_plpgsql(statement, &may_insert) {
                Some(body) => FunctionContext::plpgsql_statements(ast, &body)
                    .into_iter()
                    .map(|(embedded, context)| (embedded, context.map(Arc::new)))
                    .collect(),
                None => match ast.as_ref() {
                    pgls_query::NodeEnum::CreateFunctionStmt(create_fn) => {
                        let context =
                            FunctionContext::from_create_function(create_fn).map(Arc::new);
                        sql_function_body(ast, sql)
                            .into_iter()
                            .map(|embedded| (embedded, context.clone()))
                            .collect()
                    }
                    _ => Arc::default(),
                },
            },
            Err(_) => Arc::default(),
        };
        let mut cache = self.embedded_db.lock();
        if may_insert() {
            cache.insert(statement.clone(), Arc::clone(&embedded));
        }
        embedded
    }

    /// The tree of `statement`, or why it doesn't parse. It is only cached if `may_insert`
    /// returns `true`, which is checked while the cache is locked, so that it can't be inserted
    /// after [`Self::remove`] ran for an edit that `may_insert` doesn't know of yet.
    pub(super) fn get_or_cache_ast(
        &self,
        statement: &StatementId,
        may_insert: impl Fn() -> bool,
    ) -> Arc<ParseResult> {
        self.get_or_cache_parsed(statement, may_insert).0
    }

    /// What the scan of `statement` for client-side parameters found, which is cached with its
    /// tree, see [`get_or_cache_ast`](Self::get_or_cache_ast). The default if it doesn't parse.
    pub(super) fn get_or_cache_parameters(
        &self,
        statement: &StatementId,
        may_insert: impl Fn() -> bool,
    ) -> ParameterScan {
        self.get_or_cache_parsed(statement, may_insert).1
    }

    /// Remembers that formatting `statement` in `style` with a `;` after it returns its text and
    /// reports nothing. It is forgotten with the parse result, and not remembered without one.
    ///
    /// Cost: a lookup.
    pub(super) fn mark_formatted(&self, statement: &StatementId, style: StyleId) {
        if let Some(parsed) = self.ast_db.lock().get_mut(statement) {
            parsed.formatted_in = Some(style);
        }
    }

    /// Whether `statement` was marked with [`Self::mark_formatted`] for `style`.
    ///
    /// Cost: a lookup.
    pub(super) fn is_formatted(&self, statement: &StatementId, style: StyleId) -> bool {
        self.ast_db
            .lock()
            .get(statement)
            .is_some_and(|parsed| parsed.formatted_in == Some(style))
    }

    /// Cost: a scan of the statement for its parameters and a parse, once per text of the
    /// statement.
    fn get_or_cache_parsed(
        &self,
        statement: &StatementId,
        may_insert: impl Fn() -> bool,
    ) -> (Arc<ParseResult>, ParameterScan) {
        let mut cache = self.ast_db.lock();

        if let Some(existing) = cache.get(statement) {
            return (Arc::clone(&existing.result), existing.parameters);
        }

        let conversion = convert_to_positional_params_with_metadata(statement.content());
        let result = pgls_query::parse(&conversion.sql)
            .map_err(SyntaxDiagnostic::from)
            .and_then(|ast| {
                ast.into_root().map(Arc::new).ok_or_else(|| {
                    SyntaxDiagnostic::new("No root node found in parse result", None)
                })
            });
        let parameters = match &result {
            Ok(root) => ParameterScan {
                identifier_parameters: conversion.has_identifier_parameters,
                unknown_values: !conversion.string_replacements.is_empty()
                    || (!conversion.value_replacements.is_empty()
                        && root
                            .literal_parameters()
                            .any(|param| conversion.replaces_value(param.number))),
            },
            Err(_) => ParameterScan::default(),
        };
        let result = Arc::new(result);
        if may_insert() {
            cache.insert(
                statement.clone(),
                Parsed {
                    result: Arc::clone(&result),
                    parameters,
                    formatted_in: None,
                },
            );
        }
        (result, parameters)
    }

    /// The body of the PL/pgSQL function that `statement` creates, or of the PL/pgSQL `DO` block
    /// it is, split and compiled, see [`PlpgsqlBody::of`]. `None` for other statements, and if
    /// the body can't be found. It is only cached if `may_insert` returns `true`, see
    /// [`get_or_cache_ast`](Self::get_or_cache_ast).
    ///
    /// Cost: a scan of the statement, a split of the body and one compilation (two for a type
    /// that libpg_query doesn't know), once per text of the statement.
    pub(super) fn get_or_cache_plpgsql(
        &self,
        statement: &StatementId,
        may_insert: impl Fn() -> bool,
    ) -> Option<Arc<PlpgsqlBody>> {
        let ast = self.get_or_cache_ast(statement, &may_insert);

        let Ok(stmt) = ast.as_ref() else {
            return None;
        };
        if Language::of_statement(stmt) != Some(Language::PlPgSql) {
            return None;
        }

        let mut cache = self.plpgsql_db.lock();

        if let Some(existing) = cache.get(statement) {
            return existing.clone();
        }

        let body = PlpgsqlBody::of(stmt, statement.content()).map(Arc::new);

        if may_insert() {
            cache.insert(statement.clone(), body.clone());
        }

        body
    }
}

/// Shrinks `map` if it is less than a quarter full, so that a document that got much shorter
/// doesn't keep the memory of the statements it had.
pub(super) fn shrink<V>(map: &mut FxHashMap<StatementId, V>) {
    if map.capacity() > 4 * map.len().max(16) {
        map.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use pgls_query_ext::plpgsql_compile::PlpgsqlCompiled;

    use super::*;

    #[test]
    fn the_formatted_marker_fits_in_the_padding_of_an_entry() {
        assert_eq!(size_of::<Parsed>(), 2 * size_of::<Arc<ParseResult>>());
    }

    #[test]
    fn dropping_results_releases_the_maps() {
        let store = PgQueryStore::new();
        let statements: Vec<StatementId> = (0..200)
            .map(|i| {
                StatementId::new(&format!(
                    "create function f{i}() returns int language sql as 'select {i}';"
                ))
            })
            .collect();
        let fill = || {
            for id in &statements {
                store.get_or_cache_embedded(id, || true);
                store.get_or_cache_plpgsql(id, || true);
            }
        };

        fill();
        for id in &statements[1..] {
            store.remove(id);
        }
        store.shrink();
        assert_eq!(store.len(), 1);
        assert!(store.capacity() < 3 * 64, "{}", store.capacity());

        fill();
        assert!(!store.take().is_empty());
        assert_eq!(store.capacity(), 0);
    }

    #[test]
    fn test_positional_params_in_grant() {
        let input = "grant usage on schema public, app_public, app_hidden to :DB_ROLE;";

        let result = pgls_lexer::convert_to_positional_params(input);

        assert_eq!(
            result,
            "grant usage on schema public, app_public, app_hidden to db_role ;"
        );

        let store = PgQueryStore::new();

        let res = store.get_or_cache_ast(&StatementId::new(input), || true);

        assert!(res.is_ok());
    }

    #[test]
    fn parses_named_schema_qualifiers() {
        let cases = [
            r#"
SELECT
    customers.id
FROM staging.customers
CROSS JOIN :raw_data.migration_infos;
"#,
            "SELECT * FROM @schema.items;",
            "SELECT * FROM $schema.items;",
            r#"SELECT * FROM :"schema".items;"#,
            "SELECT * FROM :table;",
        ];

        let store = PgQueryStore::new();
        for input in cases {
            let result = store.get_or_cache_ast(&StatementId::new(input), || true);
            assert!(result.is_ok(), "failed to parse {input:?}: {result:?}");
        }
    }

    #[test]
    fn preserves_array_slice_syntax_when_normalizing_parameters() {
        let input = "SELECT array_to_string(arr[3:array_upper(arr, 1)], ',') FROM t;";
        let normalized = pgls_lexer::convert_to_positional_params(input);

        assert_eq!(normalized, input);

        let store = PgQueryStore::new();
        let result = store.get_or_cache_ast(&StatementId::new(input), || true);
        assert!(result.is_ok(), "failed to parse {input:?}: {result:?}");
    }

    #[test]
    fn test_plpgsql_syntax_error() {
        let input = "
create function test_organisation_id ()
    returns setof text
    language plpgsql
    security invoker
    as $$
    -- syntax error here
    delare
        v_organisation_id uuid;
begin
    return next is(private.organisation_id(), v_organisation_id, 'should return organisation_id of token');
end
$$;
";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.and_then(|body| body.syntax_error()).is_some());
    }

    #[test]
    fn plpgsql_syntax_errors_are_at_their_token_or_cover_the_body() {
        // A default with the same text as the body comes first, and the body has `''`.
        for (input, expected) in [
            (
                "create function f(t text default 'delare x') returns void language plpgsql as 'delare x'",
                "delare",
            ),
            (
                "create function f() returns void language plpgsql as 'begin raise notice ''x''; ende'",
                "begin raise notice ''x''; ende",
            ),
        ] {
            let store = PgQueryStore::new();
            let Some(diagnostic) = store
                .get_or_cache_plpgsql(&StatementId::new(input), || true)
                .and_then(|body| body.syntax_error())
            else {
                panic!("expected a syntax error for {input}");
            };
            let span = pgls_diagnostics::Diagnostic::location(&diagnostic)
                .span
                .expect("a span");
            assert_eq!(&input[span], expected, "{input}");
            // In the body, not the default.
            assert!(
                usize::from(span.start()) > input.find(" as ").unwrap(),
                "{input}"
            );
        }
    }

    #[test]
    fn test_plpgsql_valid() {
        let input = "
CREATE FUNCTION test_function()
    RETURNS integer
    LANGUAGE plpgsql
    AS $$
DECLARE
    counter integer := 0;
BEGIN
    counter := counter + 1;
    RETURN counter;
END;
$$;
";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.is_some_and(|body| body.function().is_some()));
    }

    #[test]
    fn test_non_plpgsql_function() {
        let input = "
CREATE FUNCTION add_numbers(a integer, b integer)
    RETURNS integer
    LANGUAGE sql
    AS $$
        SELECT a + b;
    $$;
";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.is_none());
    }

    #[test]
    fn test_non_function_statement() {
        let input = "SELECT * FROM users WHERE id = 1;";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.is_none());
    }

    #[test]
    fn test_cache_behavior() {
        let input = "
CREATE FUNCTION cached_function()
    RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE NOTICE 'Hello from cache test';
END;
$$;
";

        let store = PgQueryStore::new();
        let statement_id = StatementId::new(input);

        // First call should parse
        let res1 = store.get_or_cache_plpgsql(&statement_id, || true).unwrap();
        assert!(res1.function().is_some());

        // Second call should return cached result
        let res2 = store.get_or_cache_plpgsql(&statement_id, || true).unwrap();
        assert!(Arc::ptr_eq(&res1, &res2));
    }

    #[test]
    fn test_plpgsql_with_complex_body() {
        let input = "
CREATE FUNCTION complex_function(p_id integer)
    RETURNS TABLE(id integer, name text, status boolean)
    LANGUAGE plpgsql
    AS $$
DECLARE
    v_count integer;
    v_status boolean := true;
BEGIN
    SELECT COUNT(*) INTO v_count FROM users WHERE user_id = p_id;

    IF v_count > 0 THEN
        RETURN QUERY
        SELECT u.id, u.name, v_status
        FROM users u
        WHERE u.user_id = p_id;
    ELSE
        RAISE EXCEPTION 'User not found';
    END IF;
END;
$$;
";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.is_some_and(|body| body.function().is_some()));
    }

    #[test]
    fn test_invalid_ast() {
        let input = "CREATE FUNCTION invalid syntax here";

        let store = PgQueryStore::new();

        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);

        assert!(res.is_none());
    }

    #[test]
    fn ignores_plpgsql_errors_libpg_query_makes_up_without_a_catalog() {
        // libpg_query doesn't know the fields of an element of an array of `auth.users`.
        let input = "create function f() returns void language plpgsql as $$ declare u auth.users[]; begin u.id := 1; end $$";
        let store = PgQueryStore::new();
        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);
        assert!(
            res.as_deref().is_some_and(|body| matches!(
                body.compiled(),
                PlpgsqlCompiled::RejectedWithoutCatalog(_)
            ) && body.syntax_error().is_none()),
            "{res:?}"
        );
        // A variable of `auth.users` whose fields the body assigns is compiled as a record.
        let input = "create function f() returns void language plpgsql as $$ declare u auth.users; begin u.id := 1; end $$";
        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);
        assert!(
            res.as_deref()
                .is_some_and(|body| body.function().is_some() && body.syntax_error().is_none()),
            "{res:?}"
        );
    }

    #[test]
    fn ignores_enum_variables_in_a_multiple_item_into_list() {
        let input = "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 'sad', 1 into m, x; end $$";
        let store = PgQueryStore::new();
        let res = store.get_or_cache_plpgsql(&StatementId::new(input), || true);
        assert!(
            res.as_deref().is_some_and(|body| matches!(
                body.compiled(),
                PlpgsqlCompiled::RejectedWithoutCatalog(_)
            ) && body.syntax_error().is_none()),
            "{res:?}"
        );
    }

    #[test]
    fn a_panic_while_the_cache_is_locked_does_not_break_it() {
        let store = PgQueryStore::new();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cache = store.ast_db.lock();
            panic!("a request panicked while it held the cache");
        }));
        assert!(panicked.is_err());

        let res = store.get_or_cache_ast(&StatementId::new("select 1;"), || true);

        assert!(res.is_ok());
    }
}
