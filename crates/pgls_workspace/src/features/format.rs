use pgls_fs::PgLSPath;
use pgls_text_size::TextRange;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullFileFormattingParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    /// Optional range to format. If None, format the entire file.
    pub range: Option<TextRange>,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StatementFormatResult {
    pub original: String,
    pub formatted: String,
    /// Where `original` is in the file.
    pub range: TextRange,
    /// Where `formatted` is in the formatted file.
    pub formatted_range: TextRange,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullFormattingResult {
    /// The content that was formatted. Empty, like `formatted`, if the settings ignore the file
    /// and it isn't open: `formatted` only replaces a content that is this one.
    pub original: String,
    pub formatted: String,
    pub statements: Vec<StatementFormatResult>,
    pub diagnostics: Vec<pgls_diagnostics::serde::Diagnostic>,
}

impl PullFormattingResult {
    /// The result for a file that isn't formatted and has `content`.
    pub(crate) fn unchanged(content: &str) -> Self {
        Self {
            original: content.to_string(),
            formatted: content.to_string(),
            ..Self::default()
        }
    }
}
