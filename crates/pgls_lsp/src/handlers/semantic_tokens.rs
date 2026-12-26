use pgls_workspace::{
    WorkspaceError, catalog_wait,
    features::semantic_tokens::{
        PullSemanticTokensParams, PullSemanticTokensResult, SemanticTokenKind,
    },
};
use tower_lsp_server::ls_types::{
    self, SemanticTokenModifier, SemanticTokenType, SemanticTokens, SemanticTokensLegend,
};

use crate::{
    adapters::{from_lsp, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The token types, in the order of their indices in the legend.
const TOKEN_TYPES: [SemanticTokenType; 8] = [
    SemanticTokenType::NAMESPACE,
    SemanticTokenType::CLASS,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::FUNCTION,
    SemanticTokenType::TYPE,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::ENUM_MEMBER,
    SemanticTokenType::VARIABLE,
];

/// The bit of the `defaultLibrary` modifier, the only one in the legend.
const DEFAULT_LIBRARY: u32 = 1;

pub(crate) fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: TOKEN_TYPES.to_vec(),
        token_modifiers: vec![SemanticTokenModifier::DEFAULT_LIBRARY],
    }
}

fn token_type(kind: SemanticTokenKind) -> u32 {
    match kind {
        SemanticTokenKind::Namespace => 0,
        SemanticTokenKind::Class => 1,
        SemanticTokenKind::Property => 2,
        SemanticTokenKind::Function => 3,
        SemanticTokenKind::Type => 4,
        SemanticTokenKind::Parameter => 5,
        SemanticTokenKind::EnumMember => 6,
        SemanticTokenKind::Variable => 7,
    }
}

/// The tokens of the document, or of the statements that overlap `range`, `None` if the
/// database can't be reached or its catalog is still loading.
#[tracing::instrument(level = "debug", skip(session, doc))]
pub(crate) fn pull_semantic_tokens(
    session: &Session,
    doc: &Document,
    url: &ls_types::Uri,
    range: Option<ls_types::Range>,
) -> Result<Option<PullSemanticTokensResult>, LspError> {
    let path = session.file_path(url)?;
    let project_key = session.project_key(&path);
    // A range that ends past the end of the document, as some clients send, gets the tokens
    // of the whole document.
    let range = range.and_then(|range| {
        from_lsp::text_range(&doc.line_index, range, session.position_encoding()).ok()
    });

    let params = PullSemanticTokensParams {
        project_key,
        path,
        range,
        generation: doc.generation,
    };
    let pull = || session.workspace.pull_semantic_tokens(params);
    let pulled = if session.refreshes_semantic_tokens() {
        catalog_wait::without_waiting(pull)
    } else {
        pull()
    };
    match pulled {
        Ok(result) => {
            if result.provisional {
                session.answered_while_loading(url);
            }
            Ok(Some(result))
        }
        Err(WorkspaceError::DatabaseConnectionError(error)) => {
            session.answered_without_database(url, &error);
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// The tokens of [`pull_semantic_tokens`], encoded relative to each other as the protocol
/// requires.
pub(crate) fn semantic_tokens(
    session: &Session,
    doc: &Document,
    result: Option<PullSemanticTokensResult>,
) -> Option<SemanticTokens> {
    let result = result?;
    let encoding = session.position_encoding();
    let mut data = Vec::with_capacity(result.tokens.len());
    let mut previous = ls_types::Position::default();
    for token in result.tokens {
        // A token whose position can't be encoded is left out rather than failing the response.
        let (Ok(start), Ok(end)) = (
            to_lsp::position(&doc.line_index, token.range.start(), encoding),
            to_lsp::position(&doc.line_index, token.range.end(), encoding),
        ) else {
            continue;
        };
        // Clients only support tokens on a single line by default, and the workspace splits
        // tokens that span several lines.
        if start.line != end.line {
            continue;
        }
        let delta_line = start.line - previous.line;
        data.push(ls_types::SemanticToken {
            delta_line,
            delta_start: if delta_line == 0 {
                start.character - previous.character
            } else {
                start.character
            },
            length: end.character - start.character,
            token_type: token_type(token.kind),
            token_modifiers_bitset: if token.default_library {
                DEFAULT_LIBRARY
            } else {
                0
            },
        });
        previous = start;
    }

    Some(SemanticTokens {
        result_id: None,
        data,
    })
}
