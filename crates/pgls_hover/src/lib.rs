use std::collections::HashSet;

use pgls_catalog::{Catalog, Schema, Snapshot, Table};
use pgls_resolve::{FunctionContext, Reference};
use pgls_text_size::TextSize;
use pgls_treesitter::{TreeSitterContextParams, context::TreesitterContext};

use crate::{
    contextual_priority::prioritize_by_context,
    hoverables::Hoverable,
    hovered_node::HoveredNode,
    resolved::{
        is_sort_or_group_key, resolved_column, resolved_field, resolved_function,
        resolved_hoverable, resolved_variable,
    },
    to_markdown::format_hover_markdown,
};

mod contextual_priority;
mod hoverables;
mod hovered_node;
mod resolved;
mod to_markdown;

/// The most sizes that one hover looks up in [`RelationSizes`]: an ambiguous name can show
/// several tables, and each lookup can wait for the database.
pub const HOVER_SIZE_LOOKUPS_MAX: usize = 4;

/// The most objects of one name that one hover shows, and the number of the others after them.
/// Nobody reads more, and in a database with a schema per tenant, a table that the search path
/// doesn't find matches once per schema. The overloads of a function in one schema count once.
const HOVER_MATCHES_MAX: usize = 10;

/// The sizes of tables and schemas, which the [`Snapshot`] doesn't have: computing them for every
/// relation made it several times slower to load. Hover asks only for the objects it shows, at
/// most [`HOVER_SIZE_LOOKUPS_MAX`], and leaves the size out where the answer is `None`.
pub trait RelationSizes {
    /// The size of `table` with its indexes and TOAST, in bytes.
    fn table_bytes(&self, table: &Table) -> Option<i64>;
    /// The size of the tables, indexes and materialized views of `schema`, as `pg_size_pretty`
    /// writes it.
    fn schema_size(&self, schema: &Schema) -> Option<String>;
}

/// No sizes, e.g. without a database.
pub struct NoRelationSizes;

impl RelationSizes for NoRelationSizes {
    fn table_bytes(&self, _table: &Table) -> Option<i64> {
        None
    }

    fn schema_size(&self, _schema: &Schema) -> Option<String> {
        None
    }
}

pub struct OnHoverParams<'a> {
    pub position: TextSize,
    pub snapshot: &'a Snapshot,
    pub stmt_sql: &'a str,
    pub ts_tree: &'a tree_sitter::Tree,
    /// The references of [`pgls_resolve::resolve`] whose span contains the cursor.
    /// When one of them is of the hovered kind, hover shows the object it resolves to instead of
    /// the objects found by name.
    pub references: &'a [Reference],
    /// The function whose body the statement is in, whose parameters, PL/pgSQL variables and
    /// labels [`Reference::Parameter`], [`Reference::Variable`] and [`Reference::Label`]
    /// reference. For the names that a
    /// PL/pgSQL function declares, the function that the statement creates.
    pub function: Option<&'a FunctionContext>,
    /// The catalog as the statement sees it, for the column of a field of a record, see
    /// [`Reference::Field`]. `None` if no reference is one.
    pub catalog: Option<&'a Catalog>,
    /// The search path that `catalog` resolves names with.
    pub search_path: &'a [String],
    /// Where the sizes of the tables and schemas come from.
    pub sizes: &'a dyn RelationSizes,
}

#[tracing::instrument(level = "debug", skip_all, fields(
    text = params.stmt_sql,
    position = params.position.to_string()
))]
pub fn on_hover(params: OnHoverParams) -> Option<Vec<String>> {
    let mut lookups_left = HOVER_SIZE_LOOKUPS_MAX;
    // A name that references a parameter or variable is nothing else, whatever the grammar
    // makes of it, like `$1` or a name in a function body.
    if let Some(item) = resolved_variable(
        params.references,
        params.function,
        params.stmt_sql,
        params.position,
    ) {
        return format_hover_markdown(&item, params.snapshot)
            .ok()
            .map(|markdown| vec![markdown]);
    }
    // The field of a record, also where a statement of a PL/pgSQL body names it, outside of the
    // grammar.
    if let Some(item) = resolved_field(
        params.references,
        params.function,
        params.catalog,
        params.search_path,
        params.snapshot,
    ) {
        return format_hover_markdown(&item, params.snapshot)
            .ok()
            .map(|markdown| vec![markdown]);
    }

    let ctx = TreesitterContext::new(TreeSitterContextParams {
        position: params.position,
        text: params.stmt_sql,
        tree: params.ts_tree,
        server_version_num: params.snapshot.version.version_num,
    });

    if let Some(hovered_node) = HoveredNode::get(&ctx) {
        if let Some(item) = resolved_hoverable(
            &hovered_node,
            params.references,
            params.snapshot,
            params.stmt_sql,
            params.position,
        ) {
            let item = item.with_size(params.sizes, &mut lookups_left);
            return format_hover_markdown(&item, params.snapshot)
                .ok()
                .map(|markdown| vec![markdown]);
        }

        let items: Vec<Hoverable> = match hovered_node {
            HoveredNode::Table((schema, table_name)) => params
                .snapshot
                .find_tables(&table_name, schema.as_deref())
                .into_iter()
                .map(Hoverable::from)
                .collect(),

            HoveredNode::Column(node_identification) => match node_identification {
                (None, None, column_name) => params
                    .snapshot
                    .find_cols(&column_name, None, None)
                    .into_iter()
                    .map(Hoverable::from)
                    .collect(),

                (None, Some(table_or_alias), column_name) => {
                    // resolve alias to actual table name if needed
                    let actual_table = ctx
                        .get_mentioned_table_for_alias(table_or_alias.as_str())
                        .map(|s| s.as_str())
                        .unwrap_or(&table_or_alias);

                    params
                        .snapshot
                        .find_cols(&column_name, Some(actual_table), None)
                        .into_iter()
                        .map(Hoverable::from)
                        .collect()
                }

                (Some(schema), Some(table), column_name) => params
                    // no need to resolve table; there can't be both schema qualification and an alias.
                    .snapshot
                    .find_cols(&column_name, Some(&table), Some(&schema))
                    .into_iter()
                    .map(Hoverable::from)
                    .collect(),

                _ => vec![],
            },

            HoveredNode::Function(node_identification) => {
                let (maybe_schema, function_name) = node_identification;
                params
                    .snapshot
                    .find_functions(&function_name, maybe_schema.as_deref())
                    .into_iter()
                    .map(Hoverable::from)
                    .collect()
            }

            HoveredNode::Role(role_name) => params
                .snapshot
                .find_roles(&role_name)
                .into_iter()
                .map(Hoverable::from)
                .collect(),

            HoveredNode::Schema(schema_name) => params
                .snapshot
                .find_schema(&schema_name)
                .map(Hoverable::from)
                .map(|s| vec![s])
                .unwrap_or_default(),

            HoveredNode::PostgresType((schema, type_name)) => params
                .snapshot
                .find_type(&type_name, schema.as_deref())
                .map(Hoverable::from)
                .into_iter()
                .collect(),

            HoveredNode::Policy(_) => return None,
        };

        let (items, hidden) = limit_matches(
            prioritize_by_context(items, &ctx),
            params.snapshot,
            params.search_path,
        );
        let mut markdown_blocks: Vec<String> = items
            .into_iter()
            .map(|item| {
                let item = item.with_size(params.sizes, &mut lookups_left);
                format_hover_markdown(&item, params.snapshot)
            })
            .filter_map(Result::ok)
            .collect();
        if hidden > 0 {
            markdown_blocks.push(format!("... +{hidden} more with this name"));
        }

        (!markdown_blocks.is_empty()).then_some(markdown_blocks)
    } else {
        // The grammar doesn't cover every statement, like `CALL`, but the resolver may.
        let item = resolved_function(
            params.references,
            params.snapshot,
            params.stmt_sql,
            params.position,
        )
        .or_else(|| {
            is_sort_or_group_key(&ctx)
                .then(|| {
                    resolved_column(
                        params.references,
                        params.snapshot,
                        params.stmt_sql,
                        params.position,
                    )
                })
                .flatten()
        })?
        .with_size(params.sizes, &mut lookups_left);
        format_hover_markdown(&item, params.snapshot)
            .ok()
            .map(|markdown| vec![markdown])
    }
}

/// The first [`HOVER_MATCHES_MAX`] of `items`, which are sorted by their score, and the number of
/// the others. Up to the limit, the items stay as they are. Above it, those with the same score
/// are sorted by their schema, in the order of the search path, then `public`, then `pg_catalog`,
/// then by name.
///
/// Cost: O(n log n) comparisons of the n items, only above the limit.
fn limit_matches<'a>(
    mut items: Vec<(Hoverable<'a>, f32)>,
    snapshot: &Snapshot,
    search_path: &[String],
) -> (Vec<Hoverable<'a>>, usize) {
    let total = items.len();
    if limit_position(&items).is_some() {
        // Ends with `public`. Postgres always looks in `pg_catalog` too.
        let mut search_path = snapshot.expand_search_path(search_path);
        search_path.push("pg_catalog".to_owned());
        items.sort_by_cached_key(|(item, score)| {
            let (schema, name) = item.schema_and_name();
            let position = search_path.iter().position(|s| s == schema);
            (
                // The scores aren't negative, so their bits sort like them.
                std::cmp::Reverse(score.to_bits()),
                position.unwrap_or(search_path.len()),
                schema.to_owned(),
                name.to_owned(),
            )
        });
        if let Some(end) = limit_position(&items) {
            tracing::debug!("showing {end} of the {total} objects with the hovered name");
            items.truncate(end);
        }
    }
    let hidden = total - items.len();
    (items.into_iter().map(|(item, _)| item).collect(), hidden)
}

/// The position of the first item after [`HOVER_MATCHES_MAX`] matches, if there are more.
fn limit_position(items: &[(Hoverable, f32)]) -> Option<usize> {
    let mut matches = 0;
    let mut function_schemas = HashSet::new();
    items.iter().position(|(item, _)| {
        let is_match = match item {
            Hoverable::Function(function) => function_schemas.insert(&function.schema),
            _ => true,
        };
        matches += usize::from(is_match);
        matches > HOVER_MATCHES_MAX
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_over_drop_policy_name_returns_none() {
        let query =
            r#"drop policy if exists "Av{}atar images are publicly readable" on storage.objects;"#;
        let position = query.find("{}").unwrap();
        let sql = query.replace("{}", "");

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&sql, None).unwrap();
        let snapshot = Snapshot::default();

        let hover = on_hover(OnHoverParams {
            position: TextSize::new(position as u32),
            snapshot: &snapshot,
            stmt_sql: &sql,
            ts_tree: &tree,
            references: &[],
            function: None,
            catalog: None,
            search_path: &[],
            sizes: &NoRelationSizes,
        });

        assert!(hover.is_none());
    }

    /// Hover on `name` in `returning old.name`, by name only, as if the server had the version
    /// `version_num`.
    fn hover_returning_old(version_num: i64) -> Option<Vec<String>> {
        let query = "update users set name = 'x' returning old.na{}me";
        let position = query.find("{}").unwrap();
        let sql = query.replace("{}", "");

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&sql, None).unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.version.version_num = Some(version_num);
        snapshot.columns.push(pgls_catalog::Column {
            name: "name".into(),
            table_name: "users".into(),
            table_oid: 1,
            class_kind: pgls_catalog::ColumnClassKind::OrdinaryTable,
            number: 1,
            schema_name: "public".into(),
            type_id: 25,
            type_name: Some("text".into()),
            is_nullable: true,
            is_primary_key: false,
            is_unique: false,
            default_expr: None,
            generated: pgls_catalog::Generated::No,
            identity: pgls_catalog::Identity::No,
            varchar_length: None,
            comment: None,
        });

        on_hover(OnHoverParams {
            position: TextSize::new(position as u32),
            snapshot: &snapshot,
            stmt_sql: &sql,
            ts_tree: &tree,
            references: &[],
            function: None,
            catalog: None,
            search_path: &[],
            sizes: &NoRelationSizes,
        })
    }

    #[test]
    fn hover_finds_old_and_new_in_returning_by_name_since_postgres_18() {
        let hover = hover_returning_old(180000).expect("a hover");
        assert!(hover[0].contains("public.users.name"), "{hover:?}");
        // Before Postgres 18, `old` is no name in RETURNING.
        assert_eq!(hover_returning_old(170000), None);
    }
}
