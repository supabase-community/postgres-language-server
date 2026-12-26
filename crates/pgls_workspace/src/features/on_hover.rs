use pgls_fs::PgLSPath;
use pgls_text_size::TextSize;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OnHoverParams {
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
pub struct OnHoverResult {
    /// Can contain multiple blocks of markdown
    /// if the hovered-on item is ambiguous.
    pub(crate) markdown_blocks: Vec<String>,
    /// Whether these are from the catalog from before a schema change, because the new one is
    /// still loading and the request doesn't wait for it, see [`crate::catalog_wait`].
    #[serde(default)]
    pub provisional: bool,
}

impl IntoIterator for OnHoverResult {
    type Item = String;
    type IntoIter = <Vec<String> as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.markdown_blocks.into_iter()
    }
}
