use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FindReferencesParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    pub position: TextSize,
    /// Whether the declaration is one of the references.
    pub include_declaration: bool,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FindReferencesResult {
    /// The uses of the name at the position in the same file, in order. Empty if it isn't a
    /// variable or parameter of a PL/pgSQL function.
    pub(crate) ranges: Vec<TextRange>,
}

impl IntoIterator for FindReferencesResult {
    type Item = TextRange;
    type IntoIter = <Vec<TextRange> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.ranges.into_iter()
    }
}
