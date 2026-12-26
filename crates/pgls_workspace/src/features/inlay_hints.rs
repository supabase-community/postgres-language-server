use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullInlayHintsParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    /// The hints of the statements that overlap this range are returned.
    pub range: TextRange,
    /// The content to read, see [`crate::workspace::OpenFileResult::generation`]. If the file has
    /// another one, the request fails with `DocumentChanged`. `None` reads the content the file
    /// has.
    #[serde(default)]
    pub generation: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullInlayHintsResult {
    pub hints: Vec<InlayHint>,
    /// Whether these are from the catalog from before a schema change, because the new one is
    /// still loading and the request doesn't wait for it, see [`crate::catalog_wait`].
    #[serde(default)]
    pub provisional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InlayHint {
    /// The offset in the file that the hint is shown before.
    pub offset: TextSize,
    pub label: String,
    pub kind: InlayHintKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum InlayHintKind {
    /// The name of the parameter that a function argument is passed to.
    Parameter,
}

impl From<pgls_inlay_hints::InlayHintKind> for InlayHintKind {
    fn from(kind: pgls_inlay_hints::InlayHintKind) -> Self {
        match kind {
            pgls_inlay_hints::InlayHintKind::Parameter => Self::Parameter,
        }
    }
}
