//! Prints one statement.
//!
//! What a statement prints as only depends on its text, the style and the terminator, which is
//! what lets [`super::printer`] remember the ones that are formatted. That is why nothing here
//! takes the document, the settings, or where the statement is: what depends on those, like the
//! text around the statement or the template of the host, is up to [`super::format_document`].

use std::sync::Arc;

use pgls_pretty_print::{
    FormatConfig, FormatError, FormatStatementParams, PlpgsqlRefusal, Terminator,
};
use pgls_query::NodeEnum;
use pgls_query_ext::plpgsql_body::PlpgsqlBody;
use pgls_templating::Tagged;
use pgls_text_size::TextRange;

use super::{named_parameters::restore_named_parameters, style::FormatStyle};
use crate::workspace::{
    StatementId,
    server::{
        document_cache::{DocumentCache, ParseResult},
        sql_function,
    },
};

/// What a statement is printed from. All of it is read from the text of the statement.
pub(super) struct PrintInput<'a> {
    text: &'a str,
    ast: Arc<NodeEnum>,
    body: Body,
    /// The placeholders of the host in `text`, if it has any.
    tagged: Option<&'a Tagged>,
}

/// The body of the function that a statement creates, or of the `DO` block it is.
enum Body {
    /// None, or one that stays as written, like a SQL body with several statements.
    AsWritten,
    /// The only statement of a SQL body, with its tree and where it is in the statement.
    Sql {
        text: String,
        parsed: Arc<ParseResult>,
        range: TextRange,
    },
    Plpgsql(Arc<PlpgsqlBody>),
}

/// What printing a statement returned.
pub(super) struct Printed {
    pub(super) text: Result<String, PrintFailure>,
    /// Why the PL/pgSQL body stays as written, if the formatter refused it.
    pub(super) body_left_as_written: Option<String>,
}

/// Why a statement stays as written.
pub(super) enum PrintFailure {
    Format(FormatError),
    /// The named parameters or the placeholders couldn't be put back.
    Unrestorable,
}

impl Printed {
    /// Whether the statement is formatted: it prints as `text`, its text, and there is nothing to
    /// report.
    pub(super) fn is_unchanged(&self, text: &str) -> bool {
        self.body_left_as_written.is_none() && matches!(&self.text, Ok(printed) if printed == text)
    }
}

impl<'a> PrintInput<'a> {
    /// The input for the top-level statement `id`, whose tree is `ast`.
    ///
    /// Cost: lookups of what was parsed, else the parses.
    pub(super) fn of(
        cache: &DocumentCache,
        id: &'a StatementId,
        ast: &Arc<NodeEnum>,
        generation: u64,
    ) -> Self {
        debug_assert!(id.is_root());
        let embedded = cache.embedded(id, generation);
        // The statements of PL/pgSQL bodies are printed with their body.
        let mut statements = embedded
            .iter()
            .map(|(statement, _)| statement)
            .filter(|statement| !statement.kind.is_plpgsql());
        let body = match (statements.next(), statements.next()) {
            (Some(only), None) => Body::Sql {
                text: only.sql.clone(),
                parsed: cache.parse(&id.create_child(&only.sql), generation),
                range: only.range,
            },
            (Some(_), Some(_)) => Body::AsWritten,
            (None, _) => cache
                .plpgsql(id, generation)
                .map_or(Body::AsWritten, Body::Plpgsql),
        };
        Self {
            text: id.content(),
            ast: Arc::clone(ast),
            body,
            tagged: None,
        }
    }

    /// The input for the statement with a tag for each placeholder of the host, see [`Tagged`].
    /// `None` if it doesn't parse with them. `in_placeholder` says whether a range in the
    /// statement overlaps a placeholder.
    ///
    /// Cost: a parse.
    pub(super) fn with_placeholders(
        self,
        tagged: &'a Tagged,
        in_placeholder: impl Fn(TextRange) -> bool,
    ) -> Option<Self> {
        let converted = pgls_lexer::convert_to_positional_params(&tagged.text);
        let ast = pgls_query::parse(&converted).ok()?.into_root()?;
        let body = match self.body {
            // A body with placeholders is kept as written, so that the strings with them stay
            // the same.
            Body::Sql { range, .. } if in_placeholder(range) => Body::AsWritten,
            body => body,
        };
        Some(Self {
            text: &tagged.text,
            ast: Arc::new(ast),
            body,
            tagged: Some(tagged),
        })
    }
}

/// Prints a statement with its body.
///
/// Cost: linear in the statement: the printing, and the parses that check the output.
pub(super) fn print(
    input: PrintInput<'_>,
    FormatStyle {
        config,
        skip_fn_bodies,
    }: &FormatStyle,
    terminator: Terminator,
) -> Printed {
    let PrintInput {
        text,
        mut ast,
        body,
        tagged,
    } = input;
    let mut body_left_as_written = None;
    let formatted_body = match &body {
        _ if *skip_fn_bodies => None,
        Body::AsWritten => None,
        Body::Sql { text, parsed, .. } => print_sql_body(text, parsed, config),
        Body::Plpgsql(_) if tagged.is_some() => {
            body_left_as_written = Some(
                "the statement has template placeholders, which the formatter can't place in a \
                 PL/pgSQL body yet"
                    .to_string(),
            );
            None
        }
        // Left as written when it can't be formatted safely, see `PlpgsqlRefusal`.
        Body::Plpgsql(body) => match pgls_pretty_print::format_plpgsql_body(&ast, body, config) {
            Ok(formatted) => Some(formatted),
            Err(PlpgsqlRefusal::NotPlpgsql) => None,
            Err(refusal) => {
                body_left_as_written = Some(refusal.to_string());
                None
            }
        },
    };
    if let Some(formatted_body) = formatted_body {
        // Copies the tree only for the functions whose body is replaced.
        sql_function::set_formatted_fn_body(Arc::make_mut(&mut ast), &formatted_body);
    }
    let text = pgls_pretty_print::format_statement(FormatStatementParams {
        terminator,
        ..FormatStatementParams::new(&ast, text, config)
    })
    .map_err(PrintFailure::Format)
    .and_then(|result| {
        restore_named_parameters(text, &result.formatted, &ast, tagged)
            .ok_or(PrintFailure::Unrestorable)
    });
    Printed {
        text,
        body_left_as_written,
    }
}

/// The formatted body of a SQL function, whose only statement is `text`, or `None` if it stays as
/// written.
fn print_sql_body(text: &str, parsed: &ParseResult, config: &FormatConfig) -> Option<String> {
    let ast = parsed.as_ref().ok()?;
    let result =
        pgls_pretty_print::format_statement(FormatStatementParams::new(ast, text, config)).ok()?;
    restore_named_parameters(text, &result.formatted, ast, None)
}
