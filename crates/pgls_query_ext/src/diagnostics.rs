use pgls_diagnostics::{Category, Diagnostic, MessageAndDescription, Severity, category};
use pgls_text_size::TextRange;

/// A specialized diagnostic for the libpg_query parser.
///
/// Syntax errors are always **errors**. A statement that parses but is nested too deeply for us to
/// read ([`pgls_query::Error::TooDeep`]) is no syntax error: it is an information of the category
/// `check` that the statement isn't checked, so that it doesn't fail `check` or `format` and
/// `--skip-errors` doesn't skip its file.
#[derive(Clone, Debug, Diagnostic)]
pub struct SyntaxDiagnostic {
    #[category]
    category: &'static Category,
    #[severity]
    severity: Severity,
    /// The location where the error is occurred
    #[location(span)]
    pub span: Option<TextRange>,
    #[message]
    #[description]
    pub message: MessageAndDescription,
}

impl SyntaxDiagnostic {
    /// Create a new syntax diagnostic with the given message and optional span.
    pub fn new(message: impl Into<String>, span: Option<TextRange>) -> Self {
        SyntaxDiagnostic {
            category: category!("syntax"),
            severity: Severity::Error,
            span,
            message: MessageAndDescription::from(message.into()),
        }
    }

    /// The information that a statement isn't checked or formatted because it is nested too
    /// deeply.
    fn too_deep() -> Self {
        SyntaxDiagnostic {
            category: category!("check"),
            severity: Severity::Information,
            span: None,
            message: MessageAndDescription::from(
                "This statement is valid as far as we know, but nested too deeply for us to \
                 read, so it isn't checked or formatted."
                    .to_owned(),
            ),
        }
    }

    /// Whether this is the information about a statement that is nested too deeply to be read,
    /// and not a syntax error.
    pub fn is_too_deep(&self) -> bool {
        self.severity != Severity::Error
    }

    pub fn span(mut self, span: TextRange) -> Self {
        self.span = Some(span);
        self
    }
}

impl From<pgls_query::Error> for SyntaxDiagnostic {
    fn from(err: pgls_query::Error) -> Self {
        if err.is_too_deep() {
            SyntaxDiagnostic::too_deep()
        } else {
            SyntaxDiagnostic::new(err.to_string(), None)
        }
    }
}
