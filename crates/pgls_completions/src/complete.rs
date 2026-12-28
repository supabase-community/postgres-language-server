use pgls_statement_splitter::plpgsql::PlpgsqlSlot;
use pgls_text_size::TextSize;

use pgls_treesitter::{TreeSitterContextParams, context::TreesitterContext};

use crate::{
    builder::CompletionBuilder,
    item::CompletionItem,
    providers::{
        DerivedColumns, complete_columns, complete_functions, complete_keywords,
        complete_named_arguments, complete_parameters, complete_plpgsql_keywords,
        complete_policies, complete_roles, complete_schemas, complete_tables, complete_types,
        visible_ctes,
    },
    relevance::scoring::SharedTableNames,
    sanitization::SanitizedCompletionParams,
};

pub const LIMIT: usize = 50;

pub struct CompletionParams<'a> {
    pub position: TextSize,
    pub schema: &'a pgls_catalog::Snapshot,
    /// The catalog as the statement sees it, to find the columns of its CTEs and subqueries.
    /// Without it, only the columns of `schema` are offered.
    pub catalog: Option<&'a pgls_catalog::Catalog>,
    /// The configured search path, to resolve the CTEs and subqueries of the statement.
    pub search_path: &'a [String],
    /// The explicit search path at the statement, with what `set search_path` before it in the
    /// file changed. Of the tables of a name that several schemas have, the columns of the one it
    /// finds are ranked first.
    pub session_search_path: &'a [String],
    pub text: String,
    pub tree: &'a tree_sitter::Tree,
    /// The SQL function whose body the statement is in. Its parameters are completed.
    pub function: Option<&'a pgls_resolve::FunctionContext>,
    /// Where the statement is in a PL/pgSQL body, if it is the word at the start of a statement
    /// of the body, where its keywords are completed too, or at the type of a declaration, where
    /// only types are.
    pub plpgsql_slot: Option<PlpgsqlSlot>,
}

#[tracing::instrument(level = "debug", skip_all, fields(
    text = params.text,
    position = params.position.to_string()
))]
pub fn complete(params: CompletionParams) -> Vec<CompletionItem> {
    let uses_upper_case = params
        .text
        .split_ascii_whitespace()
        // filter out special chars and numbers
        .filter(|word| word.chars().all(|c| c.is_alphabetic()))
        .any(|t| t == t.to_ascii_uppercase());

    let (catalog, search_path, session_search_path, function, plpgsql_slot) = (
        params.catalog,
        params.search_path,
        params.session_search_path,
        params.function,
        params.plpgsql_slot,
    );
    let sanitized_params = SanitizedCompletionParams::from(params);

    let ctx = TreesitterContext::new(TreeSitterContextParams {
        position: sanitized_params.position,
        text: &sanitized_params.text,
        tree: &sanitized_params.tree,
        server_version_num: sanitized_params.schema.version.version_num,
    });

    let ctes = visible_ctes(&ctx);
    let mut builder = CompletionBuilder::new(&ctx);
    if plpgsql_slot == Some(PlpgsqlSlot::DataType) {
        complete_types(sanitized_params.schema, &mut builder);
        return builder.finish(&SharedTableNames::default());
    }

    let derived_columns = DerivedColumns::new(&ctx, catalog, search_path, function);

    complete_tables(sanitized_params.schema, &ctes, &mut builder);
    complete_functions(sanitized_params.schema, &mut builder);
    complete_columns(sanitized_params.schema, &derived_columns, &mut builder);
    complete_parameters(&ctx, function, &mut builder);
    complete_named_arguments(&ctx, sanitized_params.schema, &mut builder);
    complete_schemas(&ctx, sanitized_params.schema, &mut builder);
    complete_policies(&ctx, sanitized_params.schema, &mut builder);
    complete_roles(&ctx, sanitized_params.schema, &mut builder);
    complete_keywords(&ctx, &mut builder, uses_upper_case);
    if plpgsql_slot == Some(PlpgsqlSlot::Statement) {
        complete_plpgsql_keywords(&mut builder, uses_upper_case);
    }

    builder.finish(&SharedTableNames::new(
        &ctx,
        sanitized_params.schema,
        catalog,
        session_search_path,
    ))
}
