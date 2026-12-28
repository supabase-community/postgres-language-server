//! pglinter Postgres extension integration for database linting

mod diagnostics;
mod extension;
pub mod registry;
pub mod rule;
pub mod rules;

use pgls_analyse::{AnalysisFilter, RegistryVisitor, RuleMeta};
use pgls_catalog::{Extension, Snapshot};
use pgls_configuration::pglinter::Rules;
use sqlx::PgPool;

pub use diagnostics::{DatabaseObject, PglinterAdvices, PglinterDiagnostic};
pub use extension::RuleMessage;
pub use rule::PglinterRule;

/// PostgreSQL catalog OIDs for different object types
mod pg_catalog {
    pub(crate) const PG_CLASS: i64 = 1259; // tables, views, indexes, sequences
    pub(crate) const PG_PROC: i64 = 1255; // functions, procedures
    pub(crate) const PG_TYPE: i64 = 1247; // types
    pub(crate) const PG_NAMESPACE: i64 = 2615; // schemas
    pub(crate) const PG_ATTRIBUTE: i64 = 1249; // columns (objid=table oid, objsubid=column number)
}

/// Parameters for running pglinter
#[derive(Debug)]
pub struct PglinterParams<'a> {
    pub conn: &'a PgPool,
    pub snapshot: &'a Snapshot,
    /// The configured levels of the rules.
    pub rules: Option<&'a Rules>,
}

/// Visitor that collects enabled pglinter rules based on filter
struct RuleCollector<'a> {
    filter: &'a AnalysisFilter<'a>,
    enabled_rules: Vec<String>,
}

impl<'a> RegistryVisitor for RuleCollector<'a> {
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
        if self.filter.match_rule::<R>()
            && let Some(code) = registry::get_rule_code(R::METADATA.name)
        {
            self.enabled_rules.push(code.to_string());
        }
    }
}

fn collect_enabled_rules(filter: &AnalysisFilter<'_>) -> Vec<String> {
    let mut collector = RuleCollector {
        filter,
        enabled_rules: Vec::new(),
    };
    registry::visit_registry(&mut collector);
    collector.enabled_rules
}

/// Whether `filter` selects any rule, so whether [`run_pglinter`] has anything to report.
pub fn has_enabled_rules(filter: &AnalysisFilter<'_>) -> bool {
    !collect_enabled_rules(filter).is_empty()
}

/// Run pglinter rules against the database
pub async fn run_pglinter(
    params: PglinterParams<'_>,
    filter: &AnalysisFilter<'_>,
) -> Result<Vec<PglinterDiagnostic>, sqlx::Error> {
    let mut results = vec![];

    // Check extension installed
    let extension_installed = params
        .snapshot
        .extension("pglinter")
        .is_some_and(Extension::is_installed);

    // Collect enabled rules from config
    let enabled_rules = collect_enabled_rules(filter);

    if !extension_installed {
        if !enabled_rules.is_empty() {
            results.push(PglinterDiagnostic::extension_not_installed());
        }
        return Ok(results);
    }

    if enabled_rules.is_empty() {
        return Ok(results);
    }

    // Both queries run on one connection. The pool tests a connection with a round trip each time
    // it hands one out, and opens another one while the last is still on its way back.
    let mut connection = params.conn.acquire().await?;

    let extension_rules = extension::fetch_rules(&mut connection).await?;
    let disabled_in_extension = extension_rules.disabled();

    // Check for mismatches and collect runnable rules
    let mut runnable_rules = Vec::new();
    for rule_code in &enabled_rules {
        if disabled_in_extension.contains(rule_code.as_str()) {
            results.push(PglinterDiagnostic::rule_disabled_in_extension(rule_code));
        } else {
            runnable_rules.push(rule_code.clone());
        }
    }

    if runnable_rules.is_empty() {
        return Ok(results);
    }

    let (rule_messages, violations) = extension::fetch_messages_and_violations(
        &mut connection,
        extension_rules.has_rule_messages,
    )
    .await?;
    drop(connection);

    // Process violations, filtering by enabled rules and resolving objects from cache
    for violation in violations {
        // Skip violations for rules we're not checking
        if !runnable_rules.contains(&violation.rule_code) {
            continue;
        }

        // Resolve the object from the database snapshot
        let db_object = resolve_object_from_cache(
            params.snapshot,
            violation.classid,
            violation.objid,
            violation.objsubid,
        );

        // Get rule message if available
        let rule_message = rule_messages.get(&violation.rule_code);

        // Create a diagnostic for this violation
        if let Some(mut diag) =
            PglinterDiagnostic::from_violation(&violation.rule_code, db_object, rule_message)
        {
            // A configured level, e.g. `"howManyTableWithoutPrimaryKey": "error"`, replaces the
            // one of the extension.
            if let Some(severity) = params
                .rules
                .and_then(|rules| rules.get_configured_severity(diag.category))
            {
                diag.severity = severity;
            }
            results.push(diag);
        }
    }

    Ok(results)
}

/// Resolve a Postgres object from the database snapshot using its catalog OIDs
fn resolve_object_from_cache(
    snapshot: &Snapshot,
    classid: i64,
    objid: i64,
    objsubid: i32,
) -> Option<DatabaseObject> {
    match classid {
        pg_catalog::PG_CLASS => {
            // pg_class contains tables, views, indexes, sequences, etc.
            // Try tables first, then indexes, then sequences
            snapshot
                .find_table_by_id(objid)
                .map(|t| DatabaseObject {
                    schema: Some(t.schema.clone()),
                    name: t.name.clone(),
                    object_type: Some(format!("{:?}", t.table_kind).to_lowercase()),
                })
                .or_else(|| {
                    snapshot.find_index_by_id(objid).map(|i| DatabaseObject {
                        schema: Some(i.schema.clone()),
                        name: i.name.clone(),
                        object_type: Some("index".to_string()),
                    })
                })
                .or_else(|| {
                    snapshot.find_sequence_by_id(objid).map(|s| DatabaseObject {
                        schema: Some(s.schema.clone()),
                        name: s.name.clone(),
                        object_type: Some("sequence".to_string()),
                    })
                })
        }
        pg_catalog::PG_PROC => {
            // Functions and procedures
            snapshot.find_function_by_id(objid).map(|f| DatabaseObject {
                schema: Some(f.schema.clone()),
                name: f.name.clone(),
                object_type: Some(format!("{:?}", f.kind).to_lowercase()),
            })
        }
        pg_catalog::PG_TYPE => {
            // Types
            snapshot.find_type_by_id(objid).map(|t| DatabaseObject {
                schema: Some(t.schema.clone()),
                name: t.name.clone(),
                object_type: Some("type".to_string()),
            })
        }
        pg_catalog::PG_NAMESPACE => {
            // Schemas
            snapshot.find_schema_by_id(objid).map(|s| DatabaseObject {
                schema: None,
                name: s.name.clone(),
                object_type: Some("schema".to_string()),
            })
        }
        pg_catalog::PG_ATTRIBUTE => {
            // Columns: objid is table OID, objsubid is column number (attnum)
            // Find the column by table OID and column number
            let col_num = i64::from(objsubid);
            snapshot
                .columns
                .iter()
                .find(|c| c.table_oid == objid && c.number == col_num)
                .map(|c| DatabaseObject {
                    schema: Some(c.schema_name.clone()),
                    name: format!("{}.{}", c.table_name, c.name),
                    object_type: Some("column".to_string()),
                })
        }
        _ => {
            // Unknown catalog - we can't resolve this object from the cache
            None
        }
    }
}
