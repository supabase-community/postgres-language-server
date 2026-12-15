mod codegen;
mod comments;
mod config;
mod emitter;
mod identifiers;
mod nodes;
mod normalize;
mod renderer;
mod source;

use std::collections::{HashMap, HashSet};

use pgls_query::NodeEnum;
use pgls_query_ext::plpgsql_body::PlpgsqlBody;
use pgls_statement_splitter::plpgsql::PlpgsqlPieceKind;
use thiserror::Error;

pub(crate) use crate::codegen::token_kind::TokenKind;
use crate::comments::AttachedComments;
pub(crate) use crate::comments::Comment;
pub use crate::config::{
    CastStyle, ClauseBodyStyle, CommaStyle, FormatConfig, IndentStyle, KeywordCase, Layout,
    LogicalOperatorPlacement,
};
pub use crate::normalize::normalize_ast;
use crate::source::Source;

/// Error type for formatting operations.
#[derive(Debug, Error)]
pub enum FormatError {
    /// Parsing failed - the formatted output is not valid SQL
    #[error("Failed to parse formatted output: {message}")]
    ParseError { message: String },

    /// Rendering failed
    #[error("Failed to render: {message}")]
    RenderError { message: String },

    /// Safety check failed - formatted output has different semantics
    #[error(
        "Formatter: the formatted statement would not parse to the same tree, \
         the statement was left as written. Please report: \
         https://github.com/supabase-community/postgres-language-server/issues\n\
         Details: {message}"
    )]
    BetaUnsupported { message: String },

    /// A comment could not be placed in the formatted output.
    #[error("Formatter: {count} comment(s) could not be placed, the statement was left as written")]
    UnplaceableComment { count: usize },

    /// Reformatting a statement with comments produced a cycle instead of a fixed layout.
    #[error(
        "Formatter: comment layout did not stabilize after {passes} passes, the statement was left as written"
    )]
    NonIdempotentCommentLayout { passes: usize },

    /// The output has fewer `''` than the statement. The AST has `""` for both `''` and a string
    /// that isn't written, so the output can parse to the same AST and still mean something else.
    #[error("Formatter: the AST doesn't keep an empty string, the statement was left as written")]
    LostEmptyString,
}

/// Result of formatting a SQL statement.
#[derive(Debug)]
pub struct FormatResult {
    /// The formatted SQL string.
    pub formatted: String,
}

/// What the formatter writes after a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminator {
    /// `;`.
    Semicolon,
    /// Nothing, for a statement that a psql meta-command like `\gexec` ends: psql would run it
    /// at a `;` and again at the command.
    Omitted,
}

/// The inputs of [`format_statement`].
#[derive(Debug, Clone, Copy)]
pub struct FormatStatementParams<'a> {
    /// The parsed AST of the statement.
    pub ast: &'a NodeEnum,
    /// The source text of the statement, for its comments and identifiers as written.
    pub sql: &'a str,
    /// What follows the statement.
    pub terminator: Terminator,
    /// The user's style.
    pub config: &'a FormatConfig,
}

impl<'a> FormatStatementParams<'a> {
    /// The inputs for a statement that ends with `;`.
    pub fn new(ast: &'a NodeEnum, sql: &'a str, config: &'a FormatConfig) -> Self {
        Self {
            ast,
            sql,
            terminator: Terminator::Semicolon,
            config,
        }
    }
}

#[cfg(feature = "testing")]
impl FormatResult {
    /// Whether the output formats to itself: [`format_statement`] of the output, which checks the
    /// round trip again, returns it unchanged.
    pub fn formats_to_itself(&self, config: &FormatConfig) -> bool {
        pgls_query::parse(&self.formatted)
            .ok()
            .and_then(|parsed| parsed.into_root())
            .is_some_and(|ast| {
                format_statement(FormatStatementParams::new(&ast, &self.formatted, config))
                    .is_ok_and(|again| again.formatted == self.formatted)
            })
    }
}

#[cfg(feature = "testing")]
impl FormatConfig {
    /// Why formatting `sql` fails the round trip, if it parses as one statement and does:
    /// [`format_statement`] refuses it because its output doesn't parse back to the same
    /// statement, or its output doesn't format to itself, see [`FormatResult::formats_to_itself`],
    /// or its PL/pgSQL body doesn't, see [`Self::plpgsql_round_trip_failure`].
    /// Any other refusal is returned as the error: the statement stays as written, so nothing is
    /// checked. The oracle of the corpus test, the fuzz target `formatter_roundtrip` and the sweep
    /// over the grammar positions of the regression statements.
    pub fn round_trip_failure(&self, sql: &str) -> Result<Option<String>, FormatError> {
        let Some(ast) = pgls_query::parse(sql)
            .ok()
            .and_then(|parsed| parsed.into_root())
        else {
            return Ok(None);
        };
        match format_statement(FormatStatementParams::new(&ast, sql, self)) {
            Ok(result) if !result.formats_to_itself(self) => Ok(Some(format!(
                "formatting isn't idempotent\n{sql}\n---\n{}",
                result.formatted
            ))),
            Ok(_) => Ok(self.plpgsql_round_trip_failure(&ast, sql).unwrap_or(None)),
            Err(e @ (FormatError::ParseError { .. } | FormatError::BetaUnsupported { .. })) => {
                Ok(Some(format!("the output doesn't round-trip: {e}\n{sql}")))
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(feature = "testing")]
impl FormatConfig {
    /// Why formatting the PL/pgSQL body of `ast`, whose text is `sql`, fails the round trip: the
    /// formatted body doesn't format to itself. [`format_plpgsql_body`] checks that it compiles
    /// to the same function. The error is why the body stays as written.
    pub fn plpgsql_round_trip_failure(
        &self,
        ast: &NodeEnum,
        sql: &str,
    ) -> Result<Option<String>, PlpgsqlRefusal> {
        let written = PlpgsqlBody::of(ast, sql).ok_or(PlpgsqlRefusal::NotPlpgsql)?;
        let body = format_plpgsql_body(ast, &written, self)?;
        let mut formatted = ast.clone();
        *formatted
            .string_body_mut()
            .ok_or(PlpgsqlRefusal::NotPlpgsql)? = format!("\n{body}\n");
        let again = format_statement_unchecked(&formatted, self)
            .map_err(|e| e.to_string())
            .and_then(|output| {
                let again = PlpgsqlBody::of(&formatted, &output)
                    .ok_or_else(|| PlpgsqlRefusal::NotPlpgsql.to_string())?;
                format_plpgsql_body(&formatted, &again, self).map_err(|e| e.to_string())
            });
        Ok(match again {
            Ok(again) if again == body => None,
            again => Some(format!(
                "formatting the PL/pgSQL body isn't idempotent: {again:?}\n{sql}\n---\n{body}"
            )),
        })
    }
}

/// The statements of a text as the round trip of the formatter compares them: normalized, see
/// [`normalize_ast`], with the body of a function that parses as SQL in its deparsed form, and a
/// PL/pgSQL body that compiles ([`PlpgsqlBody::function`]) as its function, see
/// [`normalize::NormalizedPlpgsqlFunction`], since the formatter reformats both. Two texts with
/// the same statements are the same program to Postgres, which tests of a file's formatting check.
#[cfg(feature = "testing")]
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedStatements(Vec<(NodeEnum, Option<normalize::NormalizedPlpgsqlFunction>)>);

#[cfg(feature = "testing")]
impl NormalizedStatements {
    /// The statements of `sql`, if it parses.
    pub fn of(sql: &str) -> Option<Self> {
        let parsed = pgls_query::parse(sql).ok()?;
        // The text of each statement, which PL/pgSQL compiles. `stmt_len` 0 is the rest of `sql`.
        let texts = parsed.protobuf.stmts.iter().map(|raw| {
            let start = usize::try_from(raw.stmt_location).ok()?;
            match usize::try_from(raw.stmt_len).ok()? {
                0 => sql.get(start..),
                len => sql.get(start..start.checked_add(len)?),
            }
        });
        Some(Self(
            parsed
                .stmts()
                .into_iter()
                .zip(texts)
                .map(|(statement, text)| {
                    let mut statement = statement.clone();
                    let plpgsql = text
                        .and_then(|text| PlpgsqlBody::of(&statement, text))
                        .and_then(|body| {
                            Some(normalize::normalize_plpgsql_function(body.function()?))
                        });
                    if plpgsql.is_some() {
                        // The body compiles: its function stands for its text.
                        if let Some(body) = statement.string_body_mut() {
                            body.clear();
                        }
                    } else if let NodeEnum::CreateFunctionStmt(function) = &mut statement
                        && let Some(body) = function.option_value_mut("as")
                        // A body with named parameters, like `select $name` or `select :a`,
                        // parses with them converted, like the formatter reads it.
                        && let Some(deparsed) = pgls_query::parse(body)
                            .or_else(|_| {
                                pgls_query::parse(&pgls_lexer::convert_to_positional_params(body))
                            })
                            .ok()
                            .and_then(|parsed| parsed.deparse().ok())
                    {
                        *body = deparsed;
                    }
                    normalize_ast(&mut statement);
                    (statement, plpgsql)
                })
                .collect(),
        ))
    }
}

/// Format a single SQL statement from its AST.
///
/// This function takes an already-parsed AST, formats it according to the
/// configuration, and returns the formatted output.
///
/// It performs semantic verification by comparing normalized ASTs. If the
/// formatted output would have different semantics, it returns a
/// `BetaUnsupported` error.
///
/// # Returns
///
/// * `Ok(FormatResult)` - The formatted SQL
/// * `Err(FormatError)` - If formatting fails or the safety check fails
pub fn format_statement(params: FormatStatementParams<'_>) -> Result<FormatResult, FormatError> {
    const MAX_COMMENT_FORMAT_PASSES: usize = 6;

    let FormatStatementParams {
        ast,
        sql,
        terminator,
        config,
    } = params;

    let source = Source::scan(sql);
    let attached = comments::attach_comments(&source, ast);
    let has_comments = !attached.leading_by_location.is_empty()
        || !attached.trailing_by_location.is_empty()
        || !attached.before_case_end_by_location.is_empty()
        || !attached.ending_statement.is_empty()
        || !attached.unattached.is_empty();

    if !has_comments {
        return format_statement_once(ast, &source, terminator, config, attached);
    }

    let mut source = source;
    let mut current_sql: String;
    let mut current_ast = ast.clone();
    let mut attached = attached;
    let mut seen_layouts = HashSet::from([sql.to_string()]);

    for pass in 1..=MAX_COMMENT_FORMAT_PASSES {
        let result = format_statement_once(&current_ast, &source, terminator, config, attached)?;
        if result.formatted == source.sql {
            return Ok(result);
        }

        if !seen_layouts.insert(result.formatted.clone()) {
            return Err(FormatError::NonIdempotentCommentLayout { passes: pass });
        }

        current_sql = result.formatted;
        source = Source::scan(&current_sql);
        current_ast = pgls_query::parse(&current_sql)
            .map_err(|e| FormatError::ParseError {
                message: format!("Formatted SQL failed to parse: {e}"),
            })?
            .into_root()
            .ok_or_else(|| FormatError::ParseError {
                message: "No root node in parsed output (expected single statement)".to_string(),
            })?;
        attached = comments::attach_comments(&source, &current_ast);
    }

    Err(FormatError::NonIdempotentCommentLayout {
        passes: MAX_COMMENT_FORMAT_PASSES,
    })
}

/// Formats a statement exactly once, including semantic verification.
fn format_statement_once(
    ast: &NodeEnum,
    source: &Source<'_>,
    terminator: Terminator,
    config: &FormatConfig,
    attached: AttachedComments,
) -> Result<FormatResult, FormatError> {
    // A comment that no node can hold cannot be placed. Refusing here preserves the original text,
    // which is safer than emitting a statement that would silently drop it.
    if !attached.unattached.is_empty() {
        return Err(FormatError::UnplaceableComment {
            count: attached.unattached.len(),
        });
    }

    let output = render(
        ast,
        terminator,
        config,
        attached,
        identifiers::truncated_identifiers(source),
    )?;

    // The AST has `""` for both `''` and a string that isn't written, like the file of `COPY t TO ''`
    // and of `COPY t TO STDOUT`, so an output that lost an `''` can parse to the same AST.
    let empty_strings = source.empty_string_count();
    if empty_strings > 0 && Source::scan(&output).empty_string_count() < empty_strings {
        return Err(FormatError::LostEmptyString);
    }

    // Verify formatted output parses to semantically equivalent AST
    let parsed_output = pgls_query::parse(&output).map_err(|e| FormatError::ParseError {
        message: format!("Formatted SQL failed to parse: {e}"),
    })?;

    let mut output_ast = parsed_output
        .into_root()
        .ok_or_else(|| FormatError::ParseError {
            message: "No root node in parsed output (expected single statement)".to_string(),
        })?;

    let mut original_ast = ast.clone();

    // Normalize both ASTs for semantic comparison
    normalize::normalize_ast(&mut output_ast);
    normalize::normalize_ast(&mut original_ast);

    if output_ast != original_ast {
        return Err(FormatError::BetaUnsupported {
            message: "Normalized ASTs differ after formatting".to_string(),
        });
    }

    Ok(FormatResult { formatted: output })
}

/// Formats a statement without its comments and without checking that the output means the same,
/// for tests that check the output themselves.
pub fn format_statement_unchecked(
    ast: &NodeEnum,
    config: &FormatConfig,
) -> Result<String, FormatError> {
    render(
        ast,
        Terminator::Semicolon,
        config,
        AttachedComments::default(),
        Default::default(),
    )
}

/// Emits the layout events of a statement and renders them.
fn render(
    ast: &NodeEnum,
    terminator: Terminator,
    config: &FormatConfig,
    attached: AttachedComments,
    truncated_identifiers: std::collections::HashMap<String, String>,
) -> Result<String, FormatError> {
    let mut emitter = emitter::EventEmitter::with_comments(
        config.clone(),
        attached.leading_by_location,
        attached.trailing_by_location,
    );
    emitter.set_comments_before_case_end(attached.before_case_end_by_location);
    emitter.set_comments_ending_statement(attached.ending_statement);
    emitter.set_node_locations(attached.node_locations);
    emitter.set_truncated_identifiers(truncated_identifiers);
    nodes::emit_top_level_statement(&mut emitter, ast, terminator);
    let pending = emitter.pending_comments();
    if pending > 0 {
        return Err(FormatError::UnplaceableComment { count: pending });
    }

    let mut output = String::new();
    renderer::Renderer::new(&mut output, renderer::RenderConfig::from(config))
        .render(emitter.events)
        .map_err(|e| FormatError::RenderError {
            message: e.to_string(),
        })?;
    Ok(output)
}

/// The most statements a body may have to be formatted, a bound on the walks over its tree.
const PLPGSQL_STATEMENTS_MAX: u32 = 100_000;

/// Why [`format_plpgsql_body`] leaves a body as written. The message is the reason that the
/// formatter reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Error)]
pub enum PlpgsqlRefusal {
    /// The statement has no PL/pgSQL body: another language, or no string body.
    #[error("the statement has no PL/pgSQL body")]
    NotPlpgsql,
    /// libpg_query doesn't compile the body, also with variables of unknown type, and also when it
    /// only fails for want of a catalog, see [`PlpgsqlBody::compiled`].
    #[error("the formatter can't compile the body")]
    Compile,
    /// The body has more statements than [`PLPGSQL_STATEMENTS_MAX`].
    #[error(
        "the body has more than {PLPGSQL_STATEMENTS_MAX} statements, the most that the formatter \
         formats"
    )]
    TooManyStatements,
    /// A comment outside the SQL of the body, which the tree doesn't keep.
    #[error("the body has a comment outside an expression, which the formatter can't place yet")]
    Comment,
    /// A compiler option like `#variable_conflict use_column`, whose setting the tree has, but not
    /// whether it was written, which matters when the server's default differs.
    #[error(
        "the body sets a compiler option, like `#variable_conflict`, which the formatter can't \
         print yet"
    )]
    CompilerOption,
    /// A declaration the printer can't read, like an `ALIAS`, which declares no variable.
    #[error("the body has a declaration that the formatter can't print yet, like an `ALIAS`")]
    Declaration,
    /// The formatted body doesn't compile to the same function.
    #[error("the formatted body would compile to another function")]
    RoundTrip,
}

/// Formats `body`, the PL/pgSQL body of `ast`, a `CREATE FUNCTION` or `DO` statement, split and
/// compiled ([`PlpgsqlBody::of`]), like the linter reads it. Returns the formatted body, which
/// formats to itself, or why it stays as written.
///
/// The formatted statement is compiled like `body` and the two functions are compared without
/// their lines and with their SQL normalized like [`format_statement`] compares a statement. The
/// type, the collation and the cursor arguments of a declaration are written as in the body's
/// split. Its cost is linear in the size of the body: a scan of each of its expressions, the
/// parses and the printing of its SQL, and the scan, split and compile of the formatted
/// statement. `body` isn't split or compiled again.
pub fn format_plpgsql_body(
    ast: &NodeEnum,
    body: &PlpgsqlBody,
    config: &FormatConfig,
) -> Result<String, PlpgsqlRefusal> {
    debug_assert_eq!(
        ast.string_body(),
        Some(body.value()),
        "the body is that of the statement"
    );
    let function = body.function().ok_or(PlpgsqlRefusal::Compile)?;
    if function.action.is_none() {
        return Err(PlpgsqlRefusal::NotPlpgsql);
    }
    if function.nstatements > PLPGSQL_STATEMENTS_MAX {
        return Err(PlpgsqlRefusal::TooManyStatements);
    }

    let (split, text) = (body.split(), body.value());
    // Compiler options come before the block.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L381
    if split
        .pieces
        .first()
        .is_some_and(|piece| piece.kind == PlpgsqlPieceKind::Option)
    {
        return Err(PlpgsqlRefusal::CompilerOption);
    }
    // Every comment has to be in an expression, whose text the printer keeps.
    let mut comments: HashMap<&str, isize> = HashMap::new();
    for token in split.tokens.iter().filter(|token| token.is_comment()) {
        *comments
            .entry(
                text.get(std::ops::Range::<usize>::from(token.range))
                    .unwrap_or_default(),
            )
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

    let declarations = split
        .declarations_by_dno(text, function)
        .ok_or(PlpgsqlRefusal::Declaration)?;
    let mut emitter =
        emitter::EventEmitter::with_comments(config.clone(), HashMap::new(), HashMap::new());
    emitter.set_plpgsql_body(body, declarations);
    nodes::emit_plpgsql_function(&mut emitter, function);
    let mut formatted = String::new();
    // Rendering into a `String` doesn't fail.
    renderer::Renderer::new(&mut formatted, renderer::RenderConfig::from(config))
        .render(emitter.events)
        .map_err(|_| PlpgsqlRefusal::RoundTrip)?;

    let mut output_ast = ast.clone();
    *output_ast
        .string_body_mut()
        .ok_or(PlpgsqlRefusal::NotPlpgsql)? = format!("\n{formatted}\n");
    // libpg_query's deparser loses the quotes of a parameter name, so the printer writes the
    // statement.
    let output = crate::format_statement_unchecked(&output_ast, config)
        .map_err(|_| PlpgsqlRefusal::RoundTrip)?;
    let reformatted = PlpgsqlBody::of(&output_ast, &output).ok_or(PlpgsqlRefusal::RoundTrip)?;
    let same = reformatted.function().is_some_and(|reformatted| {
        normalize::normalize_plpgsql_function(function)
            == normalize::normalize_plpgsql_function(reformatted)
    });
    if !same {
        return Err(PlpgsqlRefusal::RoundTrip);
    }
    Ok(formatted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_simple_select() {
        let sql = "SELECT id, name FROM users WHERE active = true";
        let parsed = pgls_query::parse(sql).unwrap();
        let ast = parsed.into_root().unwrap();

        let config = FormatConfig::default();
        let result = format_statement(FormatStatementParams::new(&ast, sql, &config)).unwrap();

        assert!(!result.formatted.is_empty());
        // Default keyword_case is Lower, so check for lowercase
        assert!(result.formatted.contains("select"));
    }

    #[test]
    fn a_statement_with_an_omitted_terminator_has_no_semicolon() {
        let sql = "SELECT a, b FROM t ORDER BY 1";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig {
            isolate_semicolon: true,
            ..FormatConfig::default()
        };

        let result = format_statement(FormatStatementParams {
            terminator: Terminator::Omitted,
            ..FormatStatementParams::new(&ast, sql, &config)
        })
        .unwrap();

        assert_eq!(result.formatted, "select a, b from t order by 1");
    }

    #[test]
    fn a_comment_ending_a_statement_with_an_omitted_terminator_ends_the_output() {
        for (sql, expected) in [
            ("show a -- x", "show a -- x\n"),
            ("set a = a -- x", "set a = a -- x\n"),
        ] {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

            let result = format_statement(FormatStatementParams {
                terminator: Terminator::Omitted,
                ..FormatStatementParams::new(&ast, sql, &FormatConfig::default())
            })
            .unwrap();

            assert_eq!(result.formatted, expected);
        }
    }

    #[test]
    fn test_format_config_defaults() {
        let config = FormatConfig::default();
        assert_eq!(config.line_width, 100);
        assert_eq!(config.indent_size, 2);
        assert_eq!(config.layout, Layout::Fit);
    }

    #[test]
    fn a_statement_with_a_comment_is_formatted() {
        let sql = "SELECT\n-- pick the magic value\n1 FROM s.t";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- pick the magic value"));
        assert!(result.formatted.contains("select"));
    }

    #[test]
    fn a_comment_after_the_statement_terminator_is_refused() {
        let sql = "SELECT 1 FROM s.t; -- trailing";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let error = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect_err("the comment belongs to the next statement");

        assert!(matches!(error, FormatError::UnplaceableComment { .. }));
    }

    #[test]
    fn formatting_a_trailing_comment_is_idempotent() {
        let sql = "SELECT * FROM t WHERE a = 1 -- keep condition context\nAND b = 2;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("1 -- keep condition context"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_comment_before_an_order_by_clause_is_idempotent() {
        let sql = "SELECT * FROM t\n-- WHERE\n--  a is active\nORDER BY a;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- WHERE\n--  a is active\norder by a"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_trailing_comment_after_a_right_hand_operand_is_idempotent() {
        let sql = "SELECT * FROM t WHERE type_de_variable <> '011' -- exclude VAT\n;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("'011' -- exclude VAT"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_comment_after_a_list_separator_is_idempotent() {
        let sql = "SELECT a, -- temporarily omit b\nb FROM t;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- temporarily omit b"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_comment_before_a_conjunction_is_idempotent() {
        let sql = "SELECT * FROM s.t WHERE a = 1\n-- keep b out for now\nAND b = 2;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig {
            indent_size: 4,
            indent_style: IndentStyle::Tabs,
            keyword_case: KeywordCase::Upper,
            ..Default::default()
        };

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- keep b out for now"));
        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_after_an_update_target_relation_does_not_add_a_blank_line() {
        let sql = "UPDATE s.t AS x -- remove the strays\nSET a = 1";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- remove the strays\nset a = 1"));
    }

    #[test]
    fn a_comment_after_a_delete_target_relation_does_not_add_a_blank_line() {
        let sql = "DELETE FROM s.t -- only the strays\nWHERE a = 1";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- only the strays\nwhere"));
    }

    #[test]
    fn formatting_a_comment_after_a_target_relation_is_idempotent() {
        let sql = "UPDATE s.t AS x -- remove the strays\nSET a = 1";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_in_an_insert_column_list_is_kept() {
        let sql = "INSERT INTO s.t\n(\n  a\n, b -- the management type\n, c\n)\nVALUES (1, 2, 3)";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- the management type"));
    }

    #[test]
    fn formatting_a_comment_in_an_insert_column_list_is_idempotent() {
        let sql = "INSERT INTO s.t\n(\n  a\n, b -- the management type\n, c\n)\nVALUES (1, 2, 3)";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_after_a_column_type_is_kept() {
        let sql = "CREATE TABLE s.t (\n\ta int -- the magic column\n\t, b int\n)";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- the magic column"));
    }

    #[test]
    fn formatting_a_comment_after_a_column_type_is_idempotent() {
        let sql = "CREATE TABLE s.t (\n\ta int -- the magic column\n\t, b int\n)";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_closing_a_statement_is_kept() {
        let sql = "SELECT 1 FROM s.t -- trailing";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- trailing"));
    }

    #[test]
    fn a_comment_closing_a_column_list_is_kept() {
        let sql = "CREATE TABLE s.t (\n\tid uuid,\n\tkind text,\n\tmigration jsonb\n--\t\"createdAt\" timestamp,\n--\t\"updatedAt\" timestamp\n)";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("\"createdAt\" timestamp"));
        assert!(!result.formatted.contains("migration jsonb --"));
    }

    #[test]
    fn formatting_a_comment_closing_a_values_list_is_idempotent() {
        let sql = "INSERT INTO s.t VALUES\n  ('a', 'b')\n, ('c', 'd') -- the last one";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- the last one"));
        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_in_an_update_set_list_is_kept() {
        let sql =
            "UPDATE s.t SET\n-- the reason is deducted from the WHERE below\na = 1 WHERE b = 2";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(
            result
                .formatted
                .contains("-- the reason is deducted from the WHERE below")
        );
    }

    #[test]
    fn formatting_a_comment_in_an_update_set_list_is_idempotent() {
        let sql =
            "UPDATE s.t SET\n-- the reason is deducted from the WHERE below\na = 1 WHERE b = 2";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_before_a_window_definition_is_kept() {
        let sql = "SELECT bool_or(a <> b) -- has_decimal\nOVER (PARTITION BY c) FROM s.t";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- has_decimal"));
    }

    #[test]
    fn formatting_a_comment_before_a_window_definition_is_idempotent() {
        let sql = "SELECT bool_or(a <> b) -- has_decimal\nOVER (PARTITION BY c) FROM s.t";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn a_comment_before_a_with_clause_is_kept() {
        let sql =
            "INSERT INTO s.u\n-- how this table is fed\nWITH c AS (SELECT 1 AS a)\nSELECT a FROM c";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();

        let result = format_statement(FormatStatementParams::new(
            &ast,
            sql,
            &FormatConfig::default(),
        ))
        .expect("formatted");

        assert!(result.formatted.contains("-- how this table is fed"));
    }

    #[test]
    fn formatting_a_comment_before_a_with_clause_is_idempotent() {
        let sql =
            "INSERT INTO s.u\n-- how this table is fed\nWITH c AS (SELECT 1 AS a)\nSELECT a FROM c";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert_eq!(first, second);
    }

    #[test]
    fn formatting_comments_on_sequence_options_is_idempotent() {
        let sql = "CREATE SEQUENCE numbering.missions_seq AS BIGINT START 1 -- first value\n\
            MAXVALUE 36 -- last base36 value\n\
            INCREMENT 1 NO CYCLE;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- first value"));
        assert!(first.contains("-- last base36 value"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_comments_after_grouped_conditions_is_idempotent() {
        let sql = "SELECT * FROM source WHERE ((kind = 'expense' AND code = 'CR') -- expense entries\n\
            OR (kind IN ('call', 'suspense') AND code = 'CA')) -- call entries\n\
            AND journal = '19';";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- expense entries"));
        assert!(first.contains("-- call entries"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_comment_between_with_and_update_is_idempotent() {
        let sql = "WITH source AS (\n\
            (SELECT 1 AS id)\n\
            UNION ALL\n\
            (SELECT 2 AS id)\n\
            )\n\
            -- regenerate ids from the source number\n\
            -- use the last four digits when the source number is numeric\n\
            -- otherwise increment the highest source number\n\
            UPDATE target SET id = source.id FROM source WHERE target.id = source.id;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig::default();

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- regenerate ids from the source number"));
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_leading_comment_between_boolean_operands_is_idempotent() {
        let sql = r#"
SELECT *
FROM accounting_accounts
WHERE
    accounting_accounts.line_of_business = 'S'
    AND staging_buildings.co_ownership_trustee_status
    AND NOT starts_with(last_line.accounting_class_source, '71')
    -- classes for accounting_accounts for co_owner_accounts ; not handled in this file...
    AND (
        NOT starts_with(last_line.accounting_class_source, '450')
        -- ... except for those re-mapped in refining due to a missing co_owner_account_fk.
        OR starts_with(accounting_accounts.accounting_class, '473')
        OR uaf_accounts.accounting_class_target IS NOT NULL
    )
    AND NOT starts_with(accounting_accounts.accounting_class, '450')
    -- classes for accounting_accounts for banks. For now bank are handled in this file
    -- AND last_line.accounting_class_source::INT NOT BETWEEN 5000 AND 5999
    AND (
        (
            -- These are class for budgets. They'll be handled in the dedicated export.
            coalesce(last_line.accounting_class_source, '') ~ '^[0-9]+$'
            AND NOT (
                last_line.accounting_class_source >= '6000'
                AND last_line.accounting_class_source <= '6799'
            )
        )
        OR ( -- Non-numeric classes are also handled in this file
            coalesce(last_line.accounting_class_source, '') ~ '[A-Z]'
        )
    );
"#;
        let config = FormatConfig::default();

        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(first.contains("-- classes for accounting_accounts for banks"));
        assert_eq!(first, second);
    }

    #[test]
    fn test_long_in_list_fills_available_lines() {
        let sql = "
            SELECT *
            FROM calls
            WHERE variable_number NOT IN (
                '3286', '4000', '4001', '4030', '4060', '4200', '4201', '4230',
                '4260', '4500', '4501', '4530', '4560', '4600', '7001', '7201',
                '7501', '7601'
            )
        ";
        let parsed = pgls_query::parse(sql).unwrap();
        let ast = parsed.into_root().unwrap();

        let config = FormatConfig {
            line_width: 80,
            ..FormatConfig::default()
        };
        let result = format_statement(FormatStatementParams::new(&ast, sql, &config)).unwrap();

        assert_eq!(
            result.formatted,
            "select\n\
             \x20\x20*\n\
             from\n\
             \x20\x20calls\n\
             where\n\
             \x20\x20variable_number\n\
             \x20\x20not in (\n\
             \x20\x20\x20\x20'3286', '4000', '4001', '4030', '4060', '4200', '4201', '4230', '4260',\n\
             \x20\x20\x20\x20'4500', '4501', '4530', '4560', '4600', '7001', '7201', '7501', '7601'\n\
             \x20\x20);"
        );
    }

    #[test]
    fn test_long_in_list_preserves_leading_commas() {
        let sql = "
            SELECT *
            FROM calls
            WHERE variable_number NOT IN (
                '3286', '4000', '4001', '4030', '4060', '4200', '4201', '4230',
                '4260', '4500', '4501', '4530', '4560', '4600', '7001', '7201',
                '7501', '7601'
            )
        ";
        let parsed = pgls_query::parse(sql).unwrap();
        let ast = parsed.into_root().unwrap();

        let config = FormatConfig {
            line_width: 80,
            comma_style: CommaStyle::Leading,
            ..FormatConfig::default()
        };
        let result = format_statement(FormatStatementParams::new(&ast, sql, &config)).unwrap();

        assert_eq!(
            result.formatted,
            "select\n\
             \x20\x20*\n\
             from\n\
             \x20\x20calls\n\
             where\n\
             \x20\x20variable_number\n\
             \x20\x20not in (\n\
             \x20\x20\x20\x20'3286', '4000', '4001', '4030', '4060', '4200', '4201', '4230', '4260'\n\
             \x20\x20\x20\x20, '4500', '4501', '4530', '4560', '4600', '7001', '7201', '7501', '7601'\n\
             \x20\x20);"
        );
    }

    #[test]
    fn test_in_list_with_comment_preserves_leading_commas() {
        let sql = "
            SELECT *
            FROM agencies
            WHERE login NOT IN (
                '0728',
                '0730' -- recreated below
            )
        ";
        let parsed = pgls_query::parse(sql).unwrap();
        let ast = parsed.into_root().unwrap();

        let config = FormatConfig {
            comma_style: CommaStyle::Leading,
            layout: Layout::Expanded,
            ..FormatConfig::default()
        };
        let result = format_statement(FormatStatementParams::new(&ast, sql, &config)).unwrap();

        assert!(
            result
                .formatted
                .contains("'0728'\n    , '0730' -- recreated below"),
            "{}",
            result.formatted
        );
    }

    #[test]
    fn own_line_comment_stays_before_a_leading_comma() {
        let sql = "SELECT\n\
            CASE\n\
              WHEN period_number = 0\n\
                THEN starts_at + INTERVAL '1 year' * period_number + INTERVAL '1 day'\n\
              ELSE ends_at + INTERVAL '1 year' * period_number + INTERVAL '1 day'\n\
            END AS period_start\n\
            /* example\n\
               previous period\n\
              */\n\
            , CASE\n\
                WHEN period_number < 0\n\
                  THEN starts_at + INTERVAL '1 year' * period_number - INTERVAL '1 second'\n\
                ELSE ends_at + INTERVAL '1 year' * period_number - INTERVAL '1 second'\n\
              END AS period_end\n\
            FROM periods;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig {
            line_width: 100,
            comma_style: CommaStyle::Leading,
            ..Default::default()
        };

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(!first.contains(", /*"), "{first}");
        assert!(first.contains("*/\n  , case"), "{first}");
        assert_eq!(first, second);
    }

    #[test]
    fn formatting_a_multiline_block_comment_before_case_is_idempotent() {
        let sql = "SELECT id,\n\
            /* example\n\
             * previous period\n\
             */\n\
            CASE WHEN period_number < 0 THEN starts_at ELSE ends_at END AS boundary\n\
            FROM periods;";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig {
            line_width: 200,
            ..Default::default()
        };

        let first = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("first pass")
            .formatted;
        let reparsed = pgls_query::parse(&first).unwrap().into_root().unwrap();
        let second = format_statement(FormatStatementParams::new(&reparsed, &first, &config))
            .expect("second pass")
            .formatted;

        assert!(!first.contains("*/ case"));
        assert!(first.contains("period_number < 0"));
        assert_eq!(first, second);
    }

    #[test]
    fn parenthesized_boolean_groups_are_indented_when_they_wrap() {
        let sql = "SELECT * FROM accounts \
            JOIN ribs ON accounts.number = ribs.number \
            AND ((accounts.person_id = ribs.person_id AND accounts.kind = 'G') \
            OR (accounts.building_id = ribs.building_id AND accounts.kind = 'S'));";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let config = FormatConfig {
            line_width: 30,
            ..Default::default()
        };

        let formatted = format_statement(FormatStatementParams::new(&ast, sql, &config))
            .expect("formatted")
            .formatted;

        assert!(
            formatted.contains("\n    (\n      (\n        accounts.person_id"),
            "{formatted}"
        );
        assert!(
            formatted.contains("\n      (\n        accounts.building_id"),
            "{formatted}"
        );
    }
}
