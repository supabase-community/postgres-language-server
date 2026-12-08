use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GoToDefinitionParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    pub position: TextSize,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GoToDefinitionResult {
    /// Where the name at the position is declared, in the same file. Empty if it isn't a
    /// variable or parameter of a PL/pgSQL function, or its declaration wasn't found.
    pub(crate) ranges: Vec<TextRange>,
}

impl IntoIterator for GoToDefinitionResult {
    type Item = TextRange;
    type IntoIter = <Vec<TextRange> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.ranges.into_iter()
    }
}
