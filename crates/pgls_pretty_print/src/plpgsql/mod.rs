//! Formatting of the PL/pgSQL body of a `CREATE FUNCTION` or `DO` statement.
//!
//! libpg_query has no PL/pgSQL deparser, so the printer writes the body from the compiled tree of
//! [`pgls_query::parse_plpgsql`], see [`crate::nodes::plpgsql`]. The tree has no comments and
//! drops what PL/pgSQL doesn't keep, so a body stays as written when it has a comment outside its
//! SQL, sets a compiler option, has a declaration the printer can't read, or when the formatted
//! body doesn't compile to the same function, see [`PlpgsqlRefusal`].

mod declarations;
mod expr;
mod oracle;

use std::collections::HashMap;

use pgls_query::NodeEnum;
use thiserror::Error;

pub(crate) use declarations::{Declaration, Declarations, Word};
pub(crate) use expr::ExprSql;
use oracle::NormalizedFunction;

use crate::FormatConfig;
use crate::emitter::EventEmitter;
use crate::nodes::plpgsql::PlpgsqlEmitter;
use crate::renderer::{RenderConfig, Renderer};

/// The most statements a body may have to be formatted, a bound on the walks over its tree.
const PLPGSQL_STATEMENTS_MAX: u32 = 100_000;

/// Why [`format_plpgsql_body`] leaves a body as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Error)]
pub enum PlpgsqlRefusal {
    /// The statement has no PL/pgSQL body: another language, or no string body.
    #[error("the statement has no PL/pgSQL body")]
    NotPlpgsql,
    /// libpg_query doesn't compile the body, also when it only fails for want of a catalog.
    #[error("the body doesn't compile")]
    Compile,
    /// The body has more statements than [`PLPGSQL_STATEMENTS_MAX`].
    #[error("the body has more than {PLPGSQL_STATEMENTS_MAX} statements")]
    TooManyStatements,
    /// A comment outside the SQL of the body, which the tree doesn't keep.
    #[error("the body has a comment outside its SQL")]
    Comment,
    /// A compiler option like `#variable_conflict use_column`, whose setting the tree has, but not
    /// whether it was written, which matters when the server's default differs.
    #[error("the body sets a compiler option")]
    CompilerOption,
    /// A declaration the printer can't read, like an `ALIAS`, which declares no variable.
    #[error("the body has a declaration that can't be read")]
    Declaration,
    /// A statement the printer can't write from the tree.
    #[error("the body has a statement that can't be written")]
    Statement,
    /// The formatted body doesn't compile to the same function.
    #[error("the formatted body compiles to another function")]
    RoundTrip,
}

/// Formats the PL/pgSQL body of `ast`, a `CREATE FUNCTION` or `DO` statement whose text is `sql`.
/// Returns the formatted body, which formats to itself, or why it stays as written.
///
/// The body is compiled before and after formatting, and the two functions are compared without
/// their lines and with their SQL normalized like [`crate::format_statement`] compares a
/// statement. Its cost is linear in the size of the body: the compiles, a scan of the body and
/// of each of its expressions, and the parses and the printing of its SQL.
pub fn format_plpgsql_body(
    ast: &NodeEnum,
    sql: &str,
    config: &FormatConfig,
) -> Result<String, PlpgsqlRefusal> {
    let body = ast.string_body().ok_or(PlpgsqlRefusal::NotPlpgsql)?;
    let parsed = pgls_query::parse_plpgsql(sql).map_err(|_| PlpgsqlRefusal::Compile)?;
    let function = parsed
        .function()
        .filter(|function| function.action.is_some())
        .ok_or(PlpgsqlRefusal::NotPlpgsql)?;
    if function.nstatements > PLPGSQL_STATEMENTS_MAX {
        return Err(PlpgsqlRefusal::TooManyStatements);
    }

    let tokens = pgls_query::scan(body)
        .map_err(|_| PlpgsqlRefusal::Compile)?
        .tokens;
    // Compiler options come before the block, each starting with `#`.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L381
    let first = tokens.iter().find(|token| !token.is_comment());
    if first.and_then(|token| token.text(body)) == Some("#") {
        return Err(PlpgsqlRefusal::CompilerOption);
    }
    // Every comment has to be in an expression, whose text the printer keeps.
    let mut comments: HashMap<&str, isize> = HashMap::new();
    for token in tokens.iter().filter(|token| token.is_comment()) {
        *comments
            .entry(token.text(body).unwrap_or_default())
            .or_default() += 1;
    }
    if !comments.is_empty() {
        for expr in function.expressions() {
            let Ok(scan) = pgls_query::scan(&expr.query) else {
                continue;
            };
            for token in scan.tokens.iter().filter(|token| token.is_comment()) {
                if let Some(count) = token
                    .text(&expr.query)
                    .and_then(|text| comments.get_mut(text))
                {
                    *count -= 1;
                }
            }
        }
        if comments.values().any(|count| *count != 0) {
            return Err(PlpgsqlRefusal::Comment);
        }
    }

    let declarations =
        Declarations::read(body, &tokens, function).map_err(|_| PlpgsqlRefusal::Declaration)?;
    let mut emitter = EventEmitter::with_comments(config.clone(), HashMap::new(), HashMap::new());
    PlpgsqlEmitter::new(function, &declarations)
        .emit_function(&mut emitter)
        .ok_or(PlpgsqlRefusal::Statement)?;
    let mut formatted = String::new();
    Renderer::new(&mut formatted, RenderConfig::from(config))
        .render(emitter.events)
        .map_err(|_| PlpgsqlRefusal::Statement)?;

    let mut output = ast.clone();
    *output.string_body_mut().ok_or(PlpgsqlRefusal::NotPlpgsql)? = format!("\n{formatted}\n");
    // libpg_query's deparser loses the quotes of a parameter name, so the printer writes the
    // statement.
    let output = crate::format_statement_unchecked(&output, config)
        .map_err(|_| PlpgsqlRefusal::RoundTrip)?;
    let reparsed = pgls_query::parse_plpgsql(&output).map_err(|_| PlpgsqlRefusal::RoundTrip)?;
    let same = reparsed.function().is_some_and(|reformatted| {
        NormalizedFunction::of(function) == NormalizedFunction::of(reformatted)
    });
    if !same {
        return Err(PlpgsqlRefusal::RoundTrip);
    }
    Ok(formatted)
}
