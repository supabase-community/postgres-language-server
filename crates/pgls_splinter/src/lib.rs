mod convert;
mod diagnostics;
mod query;
pub mod registry;
pub mod rule;
pub mod rules;

use pgls_analyse::{AnalysisFilter, RegistryVisitor, RuleMeta};
use pgls_configuration::splinter::SplinterConfiguration;
use sqlx::{PgConnection, PgPool};

pub use diagnostics::{SplinterAdvices, SplinterDiagnostic};
pub use query::SplinterQueryResult;
pub use rule::SplinterRule;

/// The roles of a Supabase project. The rules that require Supabase only run if all of them exist.
const SUPABASE_ROLES: [&str; 3] = ["anon", "authenticated", "service_role"];

#[derive(Debug)]
pub struct SplinterParams<'a> {
    pub conn: &'a PgPool,
    /// Optional splinter configuration for global and per-rule database object filtering
    pub config: Option<&'a SplinterConfiguration>,
}

/// Visitor that collects enabled splinter rules based on filter
struct SplinterRuleCollector<'a> {
    filter: &'a AnalysisFilter<'a>,
    enabled_rules: Vec<String>, // rule names in camelCase
}

impl<'a> RegistryVisitor for SplinterRuleCollector<'a> {
    fn record_category<C: pgls_analyse::GroupCategory>(&mut self) {
        if self.filter.match_category::<C>() {
            C::record_groups(self);
        }
    }

    fn record_group<G: pgls_analyse::RuleGroup>(&mut self) {
        if self.filter.match_group::<G>() {
            G::record_rules(self);
        }
    }

    fn record_rule<R: RuleMeta>(&mut self) {
        if self.filter.match_rule::<R>() {
            self.enabled_rules.push(R::METADATA.name.to_string());
        }
    }
}

fn collect_enabled_rules(filter: &AnalysisFilter<'_>) -> Vec<String> {
    let mut collector = SplinterRuleCollector {
        filter,
        enabled_rules: Vec::new(),
    };
    crate::registry::visit_registry(&mut collector);
    collector.enabled_rules
}

/// Whether `filter` selects any rule, so whether [`run_splinter`] uses the database.
pub fn has_enabled_rules(filter: &AnalysisFilter<'_>) -> bool {
    !collect_enabled_rules(filter).is_empty()
}

/// Whether all roles of `names`, which are distinct, exist.
async fn roles_exist(conn: &mut PgConnection, names: &[&str]) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select count(*) = cardinality($1) from pg_catalog.pg_roles where rolname = any($1)",
    )
    .bind(names)
    .fetch_one(conn)
    .await
}

pub async fn run_splinter(
    params: SplinterParams<'_>,
    filter: &AnalysisFilter<'_>,
) -> Result<Vec<SplinterDiagnostic>, sqlx::Error> {
    let enabled_rules = collect_enabled_rules(filter);

    // If no rules are enabled, return before using the database
    if enabled_rules.is_empty() {
        return Ok(Vec::new());
    }

    // The role check runs in the transaction of the rules: on the pool it could open a second
    // connection, which fails for a role that is limited to one.
    // The search path is the one of the original implementation. sqlx sends the string as one simple
    // query, so setting it adds no round trip to `begin`.
    let mut tx = params
        .conn
        .begin_with("begin; set local search_path = ''")
        .await?;

    let has_supabase_roles = roles_exist(&mut tx, &SUPABASE_ROLES).await?;

    // Build dynamic SQL query from enabled rules
    // Filter out Supabase-specific rules if Supabase roles don't exist
    // SQL content is embedded at compile time using include_str! for performance
    let mut sql_queries = Vec::new();

    for rule_name in &enabled_rules {
        // Skip Supabase-specific rules if Supabase roles don't exist
        if !has_supabase_roles
            && let Some(metadata) = crate::registry::get_rule_metadata(rule_name)
            && metadata.requires_supabase
        {
            continue;
        }

        // Get embedded SQL content (compile-time included)
        if let Some(sql) = crate::registry::get_sql_content(rule_name) {
            sql_queries.push(sql);
        }
    }

    // If no SQL files could be read, return early
    if sql_queries.is_empty() {
        return Ok(Vec::new());
    }

    // Combine SQL queries with UNION ALL
    // Some SQL files are wrapped in parentheses, some are not
    // Ensure all queries are wrapped for valid UNION ALL syntax
    let processed_queries: Vec<String> = sql_queries
        .iter()
        .map(|sql: &&str| {
            let trimmed = sql.trim();
            // Wrap in parentheses if not already wrapped
            if trimmed.starts_with('(') && trimmed.ends_with(')') {
                trimmed.to_string()
            } else {
                format!("({trimmed})")
            }
        })
        .collect();
    // Add ORDER BY to ensure deterministic ordering across all results
    let combined_sql = format!(
        "SELECT * FROM (\n{}\n) AS all_results ORDER BY \"cache_key!\"",
        processed_queries.join("\n\nUNION ALL\n\n")
    );

    // Execute the combined query
    let results = sqlx::query_as::<_, SplinterQueryResult>(sqlx::AssertSqlSafe(combined_sql))
        .fetch_all(&mut *tx)
        .await?;

    tx.commit().await?;

    let mut diagnostics: Vec<SplinterDiagnostic> = results.into_iter().map(Into::into).collect();

    if let Some(config) = params.config {
        // The workspace reports invalid patterns when it loads the configuration.
        let invalid_pattern = |err: pgls_configuration::ConfigurationDiagnostic| {
            sqlx::Error::Configuration(pgls_diagnostics::PrintDescription(&err).to_string().into())
        };

        // Build global ignore matcher if patterns exist
        let global_ignore_matcher = config
            .get_global_ignore_matcher()
            .map_err(invalid_pattern)?;

        // Get per-rule ignore matchers
        let rule_matchers = config
            .rules
            .get_ignore_matchers()
            .map_err(invalid_pattern)?;

        // Filter diagnostics based on global and per-rule ignore patterns
        if global_ignore_matcher.is_some() || !rule_matchers.is_empty() {
            diagnostics.retain(|diag| {
                let object_identifier = match (&diag.advices.schema, &diag.advices.object_name) {
                    (Some(schema), Some(name)) => format!("{schema}.{name}"),
                    _ => return true, // Keep diagnostics without schema.name
                };

                // Check global ignore first
                if let Some(ref matcher) = global_ignore_matcher
                    && matcher.matches(&object_identifier)
                {
                    return false;
                }

                // Then check per-rule ignore
                let rule_name = diag.category.name().split('/').next_back().unwrap_or("");
                if let Some(matcher) = rule_matchers.get(rule_name)
                    && matcher.matches(&object_identifier)
                {
                    return false;
                }

                true
            });
        }

        // A configured level, e.g. `"unusedIndex": "error"`, replaces the level that the query
        // reports. Without one, it is the rule's own level, which is the query's.
        for diagnostic in &mut diagnostics {
            if let Some(severity) = config.rules.get_severity_from_code(diagnostic.category) {
                diagnostic.severity = severity;
            }
        }
    }

    Ok(diagnostics)
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::{SUPABASE_ROLES, roles_exist};

    /// Roles are shared by all databases of the cluster, so this creates none: the migrations of
    /// the test database create the Supabase roles, and nothing creates the `pgls_missing_*` ones.
    #[pgls_test_utils::db_test]
    async fn roles_exist_only_if_all_do(test_db: PgPool) {
        let mut conn = test_db.acquire().await.expect("a connection");
        for (names, expected) in [
            (&SUPABASE_ROLES[..], true),
            (&["anon", "authenticated", "pgls_missing_1"], false),
            // Names are case-sensitive.
            (&["anon", "authenticated", "Service_Role"], false),
            (&["pgls_missing_1", "pgls_missing_2"], false),
        ] {
            let exist = roles_exist(&mut conn, names).await.expect("the roles");
            assert_eq!(exist, expected, "{names:?}");
        }
    }
}
