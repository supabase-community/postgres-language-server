//! WASM bindings for the Postgres Language Server.
//!
//! This crate provides a WebAssembly interface for using the language server
//! in browser environments.
//!
//! # Architecture
//!
//! The WASM binding exposes two main structs:
//! - `MemoryFs`: An in-memory file system for storing SQL files
//! - `Workspace`: The main API for parsing SQL (backed by pgls_workspace)
//!
//! # Example
//!
//! ```ignore
//! // JavaScript/TypeScript usage (via Emscripten bindings)
//! const workspace = new Workspace();
//! workspace.configure('{"migrations":{"tool":"dbmate"}}');
//! workspace.set_schema(schemaJson);
//! workspace.insert_file("/query.sql", "SELECT * FROM users;");
//! const errors = workspace.parse("SELECT * FROM users;");
//! ```

use std::collections::BTreeSet;
use std::path::PathBuf;

use pgls_analyse::RuleCategories;
use pgls_configuration::{
    FormatConfiguration, Merge, PartialConfiguration, PartialFormatConfiguration,
};
use pgls_diagnostics::Diagnostic as _;
use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::Workspace as WorkspaceTrait;
use pgls_workspace::features::code_actions::{
    CodeAction, CodeActionsParams, FixFileMode, FixFileParams, FixFileResult,
};
use pgls_workspace::features::completions::{CompletionsResult, GetCompletionsParams};
use pgls_workspace::features::diagnostics::PullFileDiagnosticsParams;
use pgls_workspace::features::format::PullFileFormattingParams;
use pgls_workspace::features::goto_definition::GoToDefinitionParams;
use pgls_workspace::features::on_hover::OnHoverParams;
use pgls_workspace::features::references::FindReferencesParams;
use pgls_workspace::settings::FormatterSettings;
use pgls_workspace::workspace::{
    ChangeFileParams, CloseFileParams, IsPathIgnoredParams, OpenFileParams, ProjectKey,
    RegisterProjectFolderParams, UpdateSettingsParams,
};
use serde::{Deserialize, Serialize};

mod error;
pub mod ffi;
pub mod lsp;

pub use error::WasmError;
pub use lsp::LspHandler;

/// Simplified diagnostic for WASM output.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    /// Start offset in the file
    pub start: u32,
    /// End offset in the file
    pub end: u32,
    /// The diagnostic message
    pub message: String,
    /// Severity: "error", "warning", "info"
    pub severity: String,
    /// The category, e.g. `lint/banDropTable` or `syntax`
    pub category: String,
}

impl From<pgls_diagnostics::serde::Diagnostic> for Diagnostic {
    fn from(d: pgls_diagnostics::serde::Diagnostic) -> Self {
        let span = d.span().unwrap_or_default();
        Diagnostic {
            start: u32::from(span.start()),
            end: u32::from(span.end()),
            message: d.description_text().to_string(),
            severity: match d.get_severity() {
                pgls_diagnostics::Severity::Error | pgls_diagnostics::Severity::Fatal => {
                    "error".to_string()
                }
                pgls_diagnostics::Severity::Warning => "warning".to_string(),
                pgls_diagnostics::Severity::Information => "info".to_string(),
                pgls_diagnostics::Severity::Hint => "hint".to_string(),
            },
            category: d
                .category()
                .map(|category| category.name().to_string())
                .unwrap_or_default(),
        }
    }
}

/// Result of formatting SQL.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatResult {
    /// The formatted SQL. Statements that could not be formatted are kept verbatim.
    pub formatted: String,
    /// Diagnostics for statements that could not be formatted, and an information for each
    /// PL/pgSQL body left as written.
    pub diagnostics: Vec<Diagnostic>,
}

/// Virtual path used by [`Workspace::format_sql`] for the transient document.
const FORMAT_SQL_PATH: &str = "/__pgls_format_sql__.sql";

/// Parse formatter options from JSON.
///
/// The JSON mirrors the `format` section of `postgres-language-server.jsonc`
/// (camelCase keys, same defaults). An empty string means "use defaults".
fn parse_format_options(options_json: &str) -> Result<PartialFormatConfiguration, WasmError> {
    if options_json.trim().is_empty() {
        return Ok(PartialFormatConfiguration::default());
    }
    serde_json::from_str(options_json)
        .map_err(|e| WasmError::InvalidOptions(format!("Invalid format options: {e}")))
}

/// Simple completion item for WASM output.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionItem {
    /// The label to display
    pub label: String,
    /// The kind of completion (table, column, function, etc.)
    pub kind: String,
    /// Optional detail text
    pub detail: Option<String>,
}

/// A single SQL statement extracted from a multi-statement source.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    /// The SQL text of the statement
    pub sql: String,
    /// Start byte offset in the original SQL string
    pub start: u32,
    /// End byte offset in the original SQL string
    pub end: u32,
}

/// A range of a file, e.g. a declaration from [`Workspace::definition`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Range {
    /// Start byte offset in the file
    pub start: u32,
    /// End byte offset in the file
    pub end: u32,
}

impl From<TextRange> for Range {
    fn from(range: TextRange) -> Self {
        Range {
            start: u32::from(range.start()),
            end: u32::from(range.end()),
        }
    }
}

/// In-memory file system for storing SQL files.
///
/// This wraps `pgls_fs::MemoryFileSystem` with a simpler API
/// suitable for WASM consumers.
pub struct MemoryFs {
    inner: pgls_fs::MemoryFileSystem,
}

impl Default for MemoryFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryFs {
    /// Create a new empty file system.
    pub fn new() -> Self {
        Self {
            inner: pgls_fs::MemoryFileSystem::default(),
        }
    }

    /// Insert or update a file in the file system.
    ///
    /// # Arguments
    /// * `path` - The virtual file path (e.g., "/query.sql")
    /// * `content` - The file content as a string
    pub fn insert(&mut self, path: &str, content: &str) {
        self.inner.insert(PathBuf::from(path), content.as_bytes());
    }

    /// Remove a file from the file system.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to remove
    pub fn remove(&mut self, path: &str) {
        self.inner.remove(&PathBuf::from(path));
    }

    /// Read a file's content.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to read
    ///
    /// # Returns
    /// The file content, or an error if the file doesn't exist.
    pub fn read(&self, path: &str) -> Result<String, WasmError> {
        use pgls_fs::FileSystemExt;

        let path_buf = PathBuf::from(path);
        let mut file = self
            .inner
            .open(&path_buf)
            .map_err(|e| WasmError::FileNotFound(format!("Failed to open file '{path}': {e}")))?;

        let mut content = String::new();
        pgls_fs::File::read_to_string(&mut *file, &mut content)
            .map_err(|e| WasmError::FileNotFound(format!("Failed to read file '{path}': {e}")))?;

        Ok(content)
    }
}

/// Main workspace API for language server features.
///
/// Provides methods for parsing and SQL analysis.
/// Backed by `pgls_workspace::WorkspaceServer` for full linting capabilities.
pub struct Workspace {
    inner: pgls_workspace::workspace::server::WorkspaceServer,
    /// The project that every file belongs to
    project_key: ProjectKey,
    fs: MemoryFs,
    /// The files that are open in the inner workspace.
    open: BTreeSet<String>,
    /// The files whose last change the inner workspace doesn't have, because it skips the files
    /// that the configuration ignores. Each is a file of `fs` or `open`.
    skipped: BTreeSet<String>,
    /// The configuration set with [`Workspace::configure`]
    configuration: PartialConfiguration,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// Create a new workspace with an empty file system and no schema.
    pub fn new() -> Self {
        let inner = pgls_workspace::workspace::server::WorkspaceServer::new();

        // Register a project without a folder, which every file belongs to
        let project_key = inner
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap_or_default();

        Self {
            inner,
            project_key,
            fs: MemoryFs::new(),
            open: BTreeSet::new(),
            skipped: BTreeSet::new(),
            configuration: PartialConfiguration::default(),
        }
    }

    /// Set the configuration, in the shape of `postgres-language-server.jsonc`, e.g.
    /// `{"migrations":{"tool":"dbmate"}}`. It replaces the previous configuration;
    /// an empty string goes back to the defaults.
    ///
    /// There is no project folder, so `migrationsDir` and `after` don't apply: every file can be a
    /// migration, as without `migrationsDir` in a project.
    ///
    /// # Returns
    /// An error if the configuration is invalid. The previous configuration then stays.
    pub fn configure(&mut self, json: &str) -> Result<(), WasmError> {
        let configuration = if json.trim().is_empty() {
            PartialConfiguration::default()
        } else {
            pgls_workspace::configuration::parse_configuration(json, None)
                .map_err(|e| WasmError::InvalidConfiguration(e.to_string()))?
        };
        self.set_configuration(configuration)
    }

    /// Set the configuration. See [`Workspace::configure`].
    pub fn set_configuration(
        &mut self,
        configuration: PartialConfiguration,
    ) -> Result<(), WasmError> {
        // Settings only change section by section, so check the configuration against fresh
        // settings before dropping the current ones.
        pgls_workspace::settings::Settings::default()
            .merge_with_configuration(configuration.clone(), None, None, &[])
            .map_err(|e| WasmError::InvalidConfiguration(e.to_string()))?;

        // `replace` resets the sections of the previous configuration that the new one leaves
        // out to their defaults. The project stays the same, so the open documents pick up the
        // new migration tool.
        self.inner
            .update_settings(UpdateSettingsParams {
                project_key: self.project_key,
                configuration: configuration.clone(),
                vcs_base_path: None,
                gitignore_matches: vec![],
                workspace_directory: None,
                replace: true,
            })
            .map_err(|e| WasmError::InvalidConfiguration(e.to_string()))?;
        self.configuration = configuration;
        // The files it no longer ignores get the content they have now. Cost: O(skipped files),
        // and opening the ones that aren't ignored any more, as inserting them would.
        for path in std::mem::take(&mut self.skipped) {
            match self.fs.read(&path) {
                Ok(content) => self.sync_file(&path, content),
                Err(_) => self.close_file(&path),
            }
        }
        Ok(())
    }

    /// Set the database schema from JSON.
    ///
    /// The JSON should match the structure of `Snapshot`.
    /// This is typically exported using `postgres-language-server schema-export`.
    ///
    /// # Arguments
    /// * `json` - JSON string representation of the database snapshot
    ///
    /// # Returns
    /// An error if the JSON is invalid.
    pub fn set_schema(&self, json: &str) -> Result<(), WasmError> {
        self.inner
            .set_schema_json(json)
            .map_err(|e| WasmError::InvalidSchema(format!("Failed to set schema: {e}")))
    }

    /// Clear the current schema.
    pub fn clear_schema(&self) {
        self.inner.clear_schema();
    }

    /// Insert or update a file in the workspace.
    ///
    /// # Arguments
    /// * `path` - The virtual file path (e.g., "/query.sql")
    /// * `content` - The file content as a string
    pub fn insert_file(&mut self, path: &str, content: &str) {
        self.fs.insert(path, content);

        self.sync_file(path, content.to_string());
    }

    /// Gives the inner workspace the content of the file at `path`.
    fn sync_file(&mut self, path: &str, content: String) {
        if self.is_ignored(path) {
            self.skipped.insert(path.to_string());
            return;
        }
        self.skipped.remove(path);
        self.open.insert(path.to_string());
        // Opens the file if it isn't open. Opening an open file again would drop its caches, so
        // that every edit would split, parse and analyse the whole file.
        let _ = self.inner.change_file(ChangeFileParams {
            project_key: self.project_key,
            path: PgLSPath::new(PathBuf::from(path)),
            content,
            version: 1,
        });
    }

    /// Whether the inner workspace skips the file at `path`. Its change is applied once a
    /// configuration doesn't ignore it, see [`Workspace::set_configuration`].
    fn is_ignored(&self, path: &str) -> bool {
        self.inner
            .is_path_ignored(IsPathIgnoredParams {
                project_key: self.project_key,
                pgls_path: PgLSPath::new(PathBuf::from(path)),
            })
            .unwrap_or_default()
    }

    /// Remove a file from the workspace.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to remove
    pub fn remove_file(&mut self, path: &str) {
        self.fs.remove(path);
        self.close_file(path);
    }

    /// Closes the file at `path` in the inner workspace, if it is open there.
    fn close_file(&mut self, path: &str) {
        if !self.open.contains(path) {
            self.skipped.remove(path);
            return;
        }
        if self.is_ignored(path) {
            self.skipped.insert(path.to_string());
            return;
        }
        self.skipped.remove(path);
        self.open.remove(path);
        let _ = self.inner.close_file(CloseFileParams {
            project_key: self.project_key,
            path: PgLSPath::new(PathBuf::from(path)),
        });
    }

    /// Read a file's content.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to read
    pub fn read_file(&self, path: &str) -> Result<String, WasmError> {
        self.fs.read(path)
    }

    /// Lint a file and return diagnostics.
    ///
    /// Uses the full pgls_workspace linter for comprehensive diagnostics
    /// including lint rules, not just parse errors.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to lint
    ///
    /// # Returns
    /// A list of diagnostics, or an error if the file doesn't exist.
    pub fn lint(&self, path: &str) -> Result<Vec<Diagnostic>, WasmError> {
        // Verify file exists
        let _content = self.fs.read(path)?;

        let pgls_path = PgLSPath::new(PathBuf::from(path));
        let result = self
            .inner
            .pull_file_diagnostics(PullFileDiagnosticsParams {
                project_key: self.project_key,
                path: pgls_path,
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: vec![],
                skip: vec![],
            })
            .map_err(|e| WasmError::ParseError(format!("Lint failed: {e}")))?;

        // Convert workspace diagnostics to our simplified format
        let diagnostics = result
            .diagnostics
            .into_iter()
            .map(Diagnostic::from)
            .collect();

        Ok(diagnostics)
    }

    /// The code actions at `offset`: the fixes of the lint diagnostics there and the actions that
    /// suppress them. There is no database connection, so there are no commands.
    pub fn code_actions(&self, path: &str, offset: u32) -> Result<Vec<CodeAction>, WasmError> {
        self.fs.read(path)?;
        let result = self
            .inner
            .pull_code_actions(CodeActionsParams {
                generation: None,
                project_key: self.project_key,
                path: PgLSPath::new(PathBuf::from(path)),
                cursor_position: TextSize::from(offset),
                only: vec![],
                skip: vec![],
            })
            .map_err(|e| WasmError::ParseError(format!("Code actions failed: {e}")))?;
        Ok(result.actions)
    }

    /// The content of the file with all safe fixes applied, and with the unsafe ones too if
    /// `unsafe_fixes` is set.
    pub fn fix_file(&self, path: &str, unsafe_fixes: bool) -> Result<FixFileResult, WasmError> {
        let content = self.fs.read(path)?;
        self.inner
            .fix_file(FixFileParams {
                generation: None,
                project_key: self.project_key,
                path: PgLSPath::new(PathBuf::from(path)),
                fix_file_mode: if unsafe_fixes {
                    FixFileMode::SafeAndUnsafeFixes
                } else {
                    FixFileMode::SafeFixes
                },
                only: vec![],
                skip: vec![],
            })
            .map_err(|e| WasmError::ParseError(format!("Fixing failed: {e}")))
            // An ignored file has no fixes.
            .map(|fixed| {
                fixed.unwrap_or(FixFileResult {
                    code: content,
                    fixes_applied: 0,
                    skipped_suggested_fixes: 0,
                })
            })
    }

    /// Format a file in the workspace.
    ///
    /// Formatting is always enabled for explicit calls, regardless of the
    /// `enabled` value in the options.
    ///
    /// # Arguments
    /// * `path` - The virtual file path to format
    /// * `options_json` - Formatter options as JSON, mirroring the `format` section of the
    ///   configuration file (e.g. `{"keywordCase":"upper"}`). Pass an empty string for defaults.
    ///
    /// # Returns
    /// The formatted SQL and diagnostics for statements that could not be formatted,
    /// or an error if the file doesn't exist or the options are invalid.
    pub fn format(&self, path: &str, options_json: &str) -> Result<FormatResult, WasmError> {
        // Verify file exists
        let content = self.fs.read(path)?;

        self.format_open_document(PgLSPath::new(PathBuf::from(path)), &content, options_json)
    }

    /// Format a SQL string without adding it to the workspace.
    ///
    /// See [`Workspace::format`] for the options format.
    pub fn format_sql(&self, sql: &str, options_json: &str) -> Result<FormatResult, WasmError> {
        let pgls_path = PgLSPath::new(PathBuf::from(FORMAT_SQL_PATH));
        self.inner
            .open_file(OpenFileParams {
                project_key: self.project_key,
                path: pgls_path.clone(),
                content: sql.into(),
                version: 0,
            })
            .map_err(|e| WasmError::Internal(format!("Failed to open document: {e}")))?;

        let result = self.format_open_document(pgls_path.clone(), sql, options_json);

        let _ = self.inner.close_file(CloseFileParams {
            project_key: self.project_key,
            path: pgls_path,
        });

        result
    }

    /// Formats the file at `path`, whose content is `content`.
    fn format_open_document(
        &self,
        path: PgLSPath,
        content: &str,
        options_json: &str,
    ) -> Result<FormatResult, WasmError> {
        // The options of the call go on top of the `format` section of the configuration.
        let mut format = self.configuration.format.clone().unwrap_or_default();
        format.merge_with(parse_format_options(options_json)?);
        format.enabled = Some(true);
        // File matching does not apply to in-memory formatting.
        format.ignore = None;
        format.include = None;

        let formatter =
            FormatterSettings::new(None, FormatConfiguration::from(format)).map_err(|e| {
                WasmError::InvalidOptions(format!("Failed to apply format options: {e}"))
            })?;

        // The options only apply to this call. Changing the settings of the workspace instead
        // would drop the cached analyses of all files.
        let result = self
            .inner
            .format_file_with(
                PullFileFormattingParams {
                    generation: None,
                    project_key: self.project_key,
                    path,
                    range: None,
                },
                &formatter,
            )
            .map_err(|e| WasmError::Internal(format!("Format failed: {e}")))?;

        Ok(FormatResult {
            // The workspace doesn't have the content of an ignored file.
            formatted: if result.original == content {
                result.formatted
            } else {
                content.to_string()
            },
            diagnostics: result
                .diagnostics
                .into_iter()
                .map(Diagnostic::from)
                .collect(),
        })
    }

    /// Get completions at a position in a file.
    ///
    /// Uses the full pgls_workspace completions engine.
    ///
    /// # Arguments
    /// * `path` - The virtual file path
    /// * `offset` - The byte offset in the file
    ///
    /// # Returns
    /// A list of completion items, or an error if the file doesn't exist.
    pub fn complete(&self, path: &str, offset: u32) -> Result<Vec<CompletionItem>, WasmError> {
        // Convert workspace completions to our simplified format
        let items = self
            .completions(path, offset)?
            .into_iter()
            .map(|c| {
                let kind = match c.kind {
                    pgls_completions::CompletionItemKind::Table => "table",
                    pgls_completions::CompletionItemKind::Column => "column",
                    pgls_completions::CompletionItemKind::Parameter => "parameter",
                    pgls_completions::CompletionItemKind::Variable => "variable",
                    pgls_completions::CompletionItemKind::Function => "function",
                    pgls_completions::CompletionItemKind::Schema => "schema",
                    pgls_completions::CompletionItemKind::Policy => "policy",
                    pgls_completions::CompletionItemKind::Role => "role",
                    pgls_completions::CompletionItemKind::Keyword => "keyword",
                    pgls_completions::CompletionItemKind::Type => "type",
                };
                CompletionItem {
                    label: c.label,
                    kind: kind.to_string(),
                    detail: Some(c.description),
                }
            })
            .collect();

        Ok(items)
    }

    /// The completions with their edits, which the language server needs.
    fn completions(&self, path: &str, offset: u32) -> Result<CompletionsResult, WasmError> {
        // Verify file exists
        let _content = self.fs.read(path)?;

        self.inner
            .get_completions(GetCompletionsParams {
                generation: None,
                project_key: self.project_key,
                path: PgLSPath::new(PathBuf::from(path)),
                position: TextSize::from(offset),
            })
            .map_err(|e| WasmError::ParseError(format!("Completions failed: {e}")))
    }

    /// Get hover information at a position in a file.
    ///
    /// Uses the full pgls_workspace hover engine.
    ///
    /// # Arguments
    /// * `path` - The virtual file path
    /// * `offset` - The byte offset in the file
    ///
    /// # Returns
    /// Hover text (markdown formatted), or None if no hover info is available.
    pub fn hover(&self, path: &str, offset: u32) -> Result<Option<String>, WasmError> {
        // Verify file exists
        let _content = self.fs.read(path)?;

        let pgls_path = PgLSPath::new(PathBuf::from(path));
        let result = self
            .inner
            .on_hover(OnHoverParams {
                generation: None,
                project_key: self.project_key,
                path: pgls_path,
                position: TextSize::from(offset),
            })
            .map_err(|e| WasmError::ParseError(format!("Hover failed: {e}")))?;

        let blocks: Vec<String> = result.into_iter().collect();
        if blocks.is_empty() {
            Ok(None)
        } else {
            Ok(Some(blocks.join("\n\n")))
        }
    }

    /// Where the name at a position in a file is declared: a variable or parameter of a PL/pgSQL
    /// function. Like hover, it needs a schema.
    ///
    /// # Arguments
    /// * `path` - The virtual file path
    /// * `offset` - The byte offset in the file
    ///
    /// # Returns
    /// The ranges of the declarations in the file, empty if there are none.
    pub fn definition(&self, path: &str, offset: u32) -> Result<Vec<TextRange>, WasmError> {
        // Verify file exists
        let _content = self.fs.read(path)?;

        let result = self
            .inner
            .go_to_definition(GoToDefinitionParams {
                project_key: self.project_key,
                path: PgLSPath::new(PathBuf::from(path)),
                position: TextSize::from(offset),
                generation: None,
            })
            .map_err(|e| WasmError::ParseError(format!("Go to definition failed: {e}")))?;
        Ok(result.into_iter().collect())
    }

    /// The uses of the name at a position in a file in its PL/pgSQL function, see
    /// [`Self::definition`].
    ///
    /// # Arguments
    /// * `path` - The virtual file path
    /// * `offset` - The byte offset in the file
    /// * `include_declaration` - Whether the declaration is one of the uses
    ///
    /// # Returns
    /// The ranges of the uses in the file, in order, empty if there are none.
    pub fn references(
        &self,
        path: &str,
        offset: u32,
        include_declaration: bool,
    ) -> Result<Vec<TextRange>, WasmError> {
        // Verify file exists
        let _content = self.fs.read(path)?;

        let result = self
            .inner
            .find_references(FindReferencesParams {
                project_key: self.project_key,
                path: PgLSPath::new(PathBuf::from(path)),
                position: TextSize::from(offset),
                include_declaration,
                generation: None,
            })
            .map_err(|e| WasmError::ParseError(format!("Find references failed: {e}")))?;
        Ok(result.into_iter().collect())
    }

    /// Parse SQL and return parse errors (if any).
    ///
    /// # Arguments
    /// * `sql` - The SQL string to parse
    ///
    /// # Returns
    /// A list of parse error messages, empty if parsing succeeded. SQL that parses but is nested
    /// too deeply for us to read its tree has no parse error.
    pub fn parse(&self, sql: &str) -> Vec<String> {
        match pgls_query::parse(sql) {
            Ok(_) => vec![],
            Err(e) if e.is_too_deep() => vec![],
            Err(e) => vec![e.to_string()],
        }
    }

    /// Split SQL into individual statements.
    ///
    /// Each returned `Statement` contains the SQL text and its byte offsets
    /// in the original string.
    pub fn split_statements(&self, sql: &str) -> Vec<Statement> {
        self.inner
            .split_statements(sql)
            .into_iter()
            .filter_map(|range| {
                Some(Statement {
                    sql: sql.get(std::ops::Range::<usize>::from(range))?.to_string(),
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_basic() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/test.sql", "SELECT * FROM users;");

        // Should be able to lint without schema
        let diagnostics = workspace.lint("/test.sql").unwrap();
        // No diagnostics expected for valid SQL
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn deeply_nested_sql_has_no_parse_errors() {
        let workspace = Workspace::new();
        let deep = format!("select 1{}", " + 1".repeat(60));
        assert!(workspace.parse(&deep).is_empty());
        assert_eq!(workspace.parse(&format!("{deep} +")).len(), 1);
    }

    #[test]
    fn test_workspace_schema_with_codes_of_a_newer_postgres() {
        // A domain cycle, which Postgres can't produce, and codes that a newer Postgres could
        // have: the schema loads, and linting a cast to the domain finishes.
        let schema = r#"{
            "types": [
                {"id": 23, "name": "int4", "schema": "pg_catalog", "format": "int4",
                 "typtype": "b", "enums": {"values": []}, "attributes": {"attrs": []}},
                {"id": 901, "name": "d1", "schema": "public", "format": "d1",
                 "typtype": "d", "typbasetype": 902,
                 "enums": {"values": []}, "attributes": {"attrs": []}},
                {"id": 902, "name": "d2", "schema": "public", "format": "d2",
                 "typtype": "d", "typbasetype": 901,
                 "enums": {"values": []}, "attributes": {"attrs": []}},
                {"id": 903, "name": "future", "schema": "public", "format": "future",
                 "typtype": "x", "enums": {"values": []}, "attributes": {"attrs": []}}
            ],
            "casts": [{"source": 23, "target": 901, "context": "q", "method": "f"}],
            "operators": [{"oid": 1, "schema": "pg_catalog", "name": "!", "kind": "r",
                           "left": 23, "right": 0, "result": 23}],
            "typing_metadata": true
        }"#;
        let mut workspace = Workspace::new();
        workspace.set_schema(schema).unwrap();
        workspace.insert_file("/test.sql", "select 1::d1, 1::future;");
        workspace.lint("/test.sql").unwrap();
    }

    #[test]
    fn test_workspace_parse() {
        let workspace = Workspace::new();

        // Valid SQL
        let errors = workspace.parse("SELECT 1;");
        assert!(errors.is_empty());

        // Invalid SQL
        let errors = workspace.parse("SELEC 1;");
        assert!(!errors.is_empty());
    }

    #[test]
    fn test_workspace_split_statements() {
        let workspace = Workspace::new();

        let statements = workspace.split_statements("SELECT 1; SELECT 2;");
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[0].sql, "SELECT 1;");
        assert_eq!(statements[0].start, 0);
        assert_eq!(statements[0].end, 9);
        assert_eq!(statements[1].sql, "SELECT 2;");
        assert_eq!(statements[1].start, 10);
        assert_eq!(statements[1].end, 19);
    }

    #[test]
    fn test_workspace_split_statements_ignores_comments() {
        let workspace = Workspace::new();

        let statements = workspace.split_statements("-- comment\nSELECT 1;\n\nSELECT 2;");
        assert_eq!(statements.len(), 2);
        assert_eq!(statements[0].sql, "SELECT 1;");
        assert_eq!(statements[1].sql, "SELECT 2;");
    }

    const FORMAT_INPUT: &str = r#"CREATE TABLE "public"."t" ("id" "uuid" NOT NULL)"#;

    #[test]
    fn test_workspace_format_sql_keyword_case_upper() {
        let workspace = Workspace::new();

        let result = workspace
            .format_sql(FORMAT_INPUT, r#"{"keywordCase":"upper"}"#)
            .unwrap();
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert_eq!(
            result.formatted,
            "CREATE TABLE public.t (id uuid NOT NULL);"
        );
    }

    #[test]
    fn test_workspace_format_sql_defaults() {
        let workspace = Workspace::new();

        let result = workspace.format_sql(FORMAT_INPUT, "").unwrap();
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert_eq!(
            result.formatted,
            "create table public.t (id uuid not null);"
        );

        // Options from a previous call must not leak into the next one.
        workspace
            .format_sql(FORMAT_INPUT, r#"{"keywordCase":"upper"}"#)
            .unwrap();
        let result = workspace.format_sql(FORMAT_INPUT, "{}").unwrap();
        assert_eq!(
            result.formatted,
            "create table public.t (id uuid not null);"
        );
    }

    #[test]
    fn test_workspace_format_ignores_enabled_false() {
        let workspace = Workspace::new();

        let result = workspace
            .format_sql(FORMAT_INPUT, r#"{"enabled":false}"#)
            .unwrap();
        assert_eq!(
            result.formatted,
            "create table public.t (id uuid not null);"
        );
    }

    #[test]
    fn test_workspace_format_file() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/format.sql", "select 1;\n\nSELEC 2;\n");

        let result = workspace
            .format("/format.sql", r#"{"keywordCase":"upper"}"#)
            .unwrap();
        assert_eq!(result.formatted, "SELECT 1;\n\nSELEC 2;\n");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].severity, "error");

        assert!(workspace.format("/missing.sql", "").is_err());
    }

    #[test]
    fn test_ignored_files_keep_their_content() {
        let text = "reindex   index my_index;";
        let mut workspace = Workspace::new();
        workspace
            .configure(r#"{"files":{"include":["other.sql"]}}"#)
            .unwrap();
        workspace.insert_file("/test.sql", text);

        for unsafe_fixes in [false, true] {
            let fixed = workspace.fix_file("/test.sql", unsafe_fixes).unwrap();
            assert_eq!((fixed.code.as_str(), fixed.fixes_applied), (text, 0));
        }
        assert_eq!(workspace.format("/test.sql", "").unwrap().formatted, text);
        assert_eq!(workspace.format_sql(text, "").unwrap().formatted, text);
    }

    #[test]
    fn test_workspace_format_invalid_options() {
        let workspace = Workspace::new();

        assert!(matches!(
            workspace.format_sql("select 1", r#"{"keywordCase":"shout"}"#),
            Err(WasmError::InvalidOptions(_))
        ));
        assert!(matches!(
            workspace.format_sql("select 1", r#"{"unknownOption":true}"#),
            Err(WasmError::InvalidOptions(_))
        ));
    }

    /// A dbmate migration that runs without a transaction.
    const DBMATE_MIGRATION: &str = "-- migrate:up transaction:false\nreindex index my_index;\n";

    fn safe_fixes(workspace: &Workspace, path: &str) -> String {
        workspace.fix_file(path, false).unwrap().code.to_lowercase()
    }

    #[test]
    fn test_workspace_configure_section_markers() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/dbmate.sql", DBMATE_MIGRATION);
        let goose = "-- +goose NO TRANSACTION\n-- +goose Up\nreindex index my_index;\n";
        workspace.insert_file("/goose.sql", goose);

        // Without section markers, we don't know whether the migration tool runs the file in a
        // transaction, so the fix that adds CONCURRENTLY is unsafe.
        assert_eq!(safe_fixes(&workspace, "/dbmate.sql"), DBMATE_MIGRATION);

        workspace
            .configure(r#"{"migrations":{"tool":"dbmate"}}"#)
            .unwrap();
        assert_eq!(
            safe_fixes(&workspace, "/dbmate.sql"),
            "-- migrate:up transaction:false\nreindex index concurrently my_index;\n"
        );

        // Comments and trailing commas are allowed, like in the configuration file.
        workspace
            .configure("{\n  // goose\n  \"migrations\": { \"tool\": \"goose\" },\n}")
            .unwrap();
        assert_eq!(
            safe_fixes(&workspace, "/goose.sql"),
            "-- +goose no transaction\n-- +goose up\nreindex index concurrently my_index;\n"
        );
    }

    #[test]
    fn test_workspace_configure_replaces_configuration() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/dbmate.sql", DBMATE_MIGRATION);
        workspace
            .configure(r#"{"migrations":{"tool":"dbmate"}}"#)
            .unwrap();

        // An invalid configuration keeps the previous one.
        assert!(matches!(
            workspace.configure(r#"{"migrations":{"tool":"flyway"}}"#),
            Err(WasmError::InvalidConfiguration(_))
        ));
        assert!(matches!(
            workspace.configure(r#"{"files":{"ignore":["["]}}"#),
            Err(WasmError::InvalidConfiguration(_))
        ));
        assert_ne!(safe_fixes(&workspace, "/dbmate.sql"), DBMATE_MIGRATION);

        // A configuration without `migrations` drops the section markers.
        workspace
            .configure(r#"{"linter":{"enabled":true}}"#)
            .unwrap();
        assert_eq!(safe_fixes(&workspace, "/dbmate.sql"), DBMATE_MIGRATION);

        workspace
            .configure(r#"{"linter":{"enabled":false}}"#)
            .unwrap();
        assert!(workspace.lint("/dbmate.sql").unwrap().is_empty());
        workspace.configure("").unwrap();
        assert!(!workspace.lint("/dbmate.sql").unwrap().is_empty());
    }

    #[test]
    fn test_workspace_format_keeps_configuration() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/dbmate.sql", DBMATE_MIGRATION);
        workspace
            .configure(r#"{"format":{"keywordCase":"upper"},"migrations":{"tool":"dbmate"}}"#)
            .unwrap();

        // The options of a call go on top of the `format` section of the configuration.
        let result = workspace.format_sql(FORMAT_INPUT, "").unwrap();
        assert_eq!(
            result.formatted,
            "CREATE TABLE public.t (id uuid NOT NULL);"
        );
        let result = workspace
            .format_sql(FORMAT_INPUT, r#"{"typeCase":"upper"}"#)
            .unwrap();
        assert_eq!(
            result.formatted,
            "CREATE TABLE public.t (id UUID NOT NULL);"
        );
        let result = workspace.format_sql(FORMAT_INPUT, "").unwrap();
        assert_eq!(
            result.formatted,
            "CREATE TABLE public.t (id uuid NOT NULL);"
        );
        workspace.format("/dbmate.sql", "").unwrap();

        // Formatting keeps the rest of the configuration.
        assert_eq!(
            safe_fixes(&workspace, "/dbmate.sql"),
            "-- migrate:up transaction:false\nreindex index concurrently my_index;\n"
        );
    }

    #[test]
    fn test_workspace_edits_and_formatting_keep_the_caches() {
        let mut workspace = Workspace::new();
        let path = PgLSPath::new("/test.sql");
        let stats = |workspace: &Workspace| workspace.inner.document_cache_stats(&path).unwrap();
        let sql = "select 1;\nselect 2;\nselect 3;\n";
        workspace.insert_file("/test.sql", sql);
        workspace.lint("/test.sql").unwrap();
        assert_eq!(stats(&workspace).parse_results, 3);

        // An edit only drops what is cached for the statement it changes.
        workspace.insert_file("/test.sql", &sql.replace('3', "34"));
        assert_eq!(stats(&workspace).parse_results, 2);

        // Formatting, also of another text, keeps the analysis.
        workspace.lint("/test.sql").unwrap();
        assert!(stats(&workspace).analysis);
        let options = r#"{"keywordCase":"upper"}"#;
        workspace.format("/test.sql", options).unwrap();
        workspace.format_sql("select 4", options).unwrap();
        // A read gives the document the current settings, which drops the analysis if they changed.
        workspace.hover("/test.sql", 0).unwrap();
        assert!(stats(&workspace).analysis);
    }

    /// The inner workspace skips the changes of ignored files. Their diagnostics used to be those
    /// of the content before, or missing, until the next edit after they weren't ignored any more.
    #[test]
    fn test_workspace_files_changed_while_ignored() {
        let mut workspace = Workspace::new();
        let bad = "selec 1;";
        workspace.insert_file("/edited.sql", bad);
        workspace.insert_file("/removed.sql", bad);
        workspace
            .configure(r#"{"files":{"ignore":["*.sql"]}}"#)
            .unwrap();
        workspace.insert_file("/edited.sql", "select 1;");
        workspace.insert_file("/new.sql", bad);
        workspace.remove_file("/removed.sql");
        assert!(workspace.lint("/new.sql").unwrap().is_empty());

        workspace.configure("").unwrap();
        assert!(workspace.lint("/edited.sql").unwrap().is_empty());
        assert_eq!(workspace.lint("/new.sql").unwrap().len(), 1);
        let removed = PgLSPath::new("/removed.sql");
        assert!(workspace.inner.document_cache_stats(&removed).is_none());
        assert!(workspace.skipped.is_empty());
        assert_eq!(workspace.open.len(), 2);
    }

    #[test]
    fn test_memory_fs() {
        let mut fs = MemoryFs::new();
        fs.insert("/test.sql", "SELECT 1;");

        let content = fs.read("/test.sql").unwrap();
        assert_eq!(content, "SELECT 1;");

        fs.remove("/test.sql");
        assert!(fs.read("/test.sql").is_err());
    }
}
