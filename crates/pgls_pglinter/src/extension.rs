//! The queries to the pglinter extension: the rules it disables, its rule messages and the
//! violations it finds.
//!
//! They use the simple query protocol, which takes one round trip for any number of statements.
//! sqlx prepares other queries first, which takes a second round trip and leaves a prepared
//! statement behind.

use futures_util::TryStreamExt;
use rustc_hash::{FxHashMap, FxHashSet};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Either, FromRow, PgConnection, Row};

/// Uses the rules table directly since show_rules() only outputs to NOTICE. The extension has
/// the messages table since v1.1.0.
const RULES: &str = "
SELECT
    coalesce(array_agg(code) FILTER (WHERE NOT enable), '{}') AS disabled_rules,
    EXISTS (
        SELECT 1 FROM information_schema.tables
        WHERE table_schema = 'pglinter' AND table_name = 'rule_messages'
    ) AS has_rule_messages
FROM pglinter.rules";

const VIOLATIONS: &str =
    "SELECT rule_code, classid::bigint, objid::bigint, objsubid FROM pglinter.get_violations()";

const RULE_MESSAGES: &str = "SELECT code, rule_msg FROM pglinter.rule_messages";

/// What the extension says about its rules.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ExtensionRules {
    disabled_rules: Vec<String>,
    /// Whether the table pglinter.rule_messages exists.
    pub(crate) has_rule_messages: bool,
}

impl ExtensionRules {
    pub(crate) fn disabled(&self) -> FxHashSet<&str> {
        self.disabled_rules.iter().map(String::as_str).collect()
    }
}

/// A violation row returned by pglinter.get_violations()
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ViolationRow {
    pub(crate) rule_code: String,
    pub(crate) classid: i64,
    pub(crate) objid: i64,
    pub(crate) objsubid: i32,
}

/// Rule message from pglinter.rule_messages table (pglinter v1.1.0+)
#[derive(Debug, Clone, Default)]
pub struct RuleMessage {
    /// Severity level (e.g., "WARNING", "ERROR")
    pub severity: String,
    /// Message template with {object} placeholder
    pub message: String,
    /// Detailed advice/description
    pub advices: String,
    /// List of fix suggestions
    pub infos: Vec<String>,
}

/// Raw JSON structure from pglinter.rule_messages
#[derive(Debug, serde::Deserialize)]
struct RuleMessageJson {
    severity: Option<String>,
    message: Option<String>,
    advices: Option<String>,
    infos: Option<Vec<String>>,
}

/// Fetches which rules the extension disables and whether it has rule messages.
pub(crate) async fn fetch_rules(conn: &mut PgConnection) -> Result<ExtensionRules, sqlx::Error> {
    let row = sqlx::raw_sql(RULES).fetch_one(conn).await?;
    ExtensionRules::from_row(&row)
}

/// Fetches the messages of the rules, none if the extension doesn't have them, and all violations.
pub(crate) async fn fetch_messages_and_violations(
    conn: &mut PgConnection,
    has_rule_messages: bool,
) -> Result<(FxHashMap<String, RuleMessage>, Vec<ViolationRow>), sqlx::Error> {
    // Two statements, because a message joined to each violation would be sent once per violation.
    let query = if has_rule_messages {
        format!("{RULE_MESSAGES}; {VIOLATIONS}")
    } else {
        VIOLATIONS.to_string()
    };
    let mut results = sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(conn);

    let mut messages = FxHashMap::default();
    let mut violations = Vec::new();
    let mut in_messages = has_rule_messages;
    while let Some(result) = results.try_next().await? {
        match result {
            // The end of a statement: the violations come after the messages.
            Either::Left(_) => in_messages = false,
            Either::Right(row) if in_messages => {
                let (code, message) = rule_message(&row)?;
                messages.insert(code, message);
            }
            Either::Right(row) => violations.push(ViolationRow::from_row(&row)?),
        }
    }

    Ok((messages, violations))
}

fn rule_message(row: &PgRow) -> Result<(String, RuleMessage), sqlx::Error> {
    let code = row.try_get("code")?;
    let sqlx::types::Json(json) =
        row.try_get::<sqlx::types::Json<RuleMessageJson>, _>("rule_msg")?;
    let message = RuleMessage {
        severity: json.severity.unwrap_or_default(),
        message: json.message.unwrap_or_default(),
        advices: json.advices.unwrap_or_default(),
        infos: json.infos.unwrap_or_default(),
    };
    Ok((code, message))
}
