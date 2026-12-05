use std::io;

use pgls_console::markup;
use pgls_diagnostics::{
    Advices, Category, Diagnostic, LogCategory, MessageAndDescription, Severity, Visit, category,
};
use pgls_line_index::offset_of_char_position;
use pgls_query::protobuf::PLpgSqlFunction;
use pgls_query_ext::plpgsql_body::PlpgsqlBody;
use pgls_text_size::{TextRange, TextSize};

use crate::{PlPgSqlCheckIssue, PlPgSqlCheckResult, Query};

/// A specialized diagnostic for plpgsql_check.
#[derive(Clone, Debug, Diagnostic)]
pub struct PlPgSqlCheckDiagnostic {
    /// `plpgsql_check`, or the category of the lint rule that reports the issue without a
    /// database, see [`PlPgSqlCheckIssue::rule`].
    #[category]
    pub category: &'static Category,
    #[location(span)]
    pub span: Option<TextRange>,
    #[description]
    #[message]
    pub message: MessageAndDescription,
    #[advice]
    pub advices: PlPgSqlCheckAdvices,
    #[severity]
    pub severity: Severity,
}

#[derive(Debug, Clone)]
pub struct PlPgSqlCheckAdvices {
    pub code: Option<String>,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// the relation (table or view) where the issue was found, if applicable
    /// only applicable for trigger functions
    pub relation: Option<String>,
}

impl Advices for PlPgSqlCheckAdvices {
    fn record(&self, visitor: &mut dyn Visit) -> io::Result<()> {
        // Show the error code if available
        if let Some(code) = non_empty(self.code.as_deref()) {
            visitor.record_log(
                LogCategory::Error,
                &markup! { "SQL State: " <Emphasis>{code}</Emphasis> },
            )?;
        }

        // Show detail and hint information from plpgsql_check if available.
        if let Some(detail) = non_empty(self.detail.as_deref()) {
            visitor.record_log(LogCategory::Info, &markup! { "Detail: " {detail} })?;
        }

        if let Some(hint) = non_empty(self.hint.as_deref()) {
            visitor.record_log(LogCategory::Info, &markup! { "Hint: " {hint} })?;
        }

        // Show relation information if available
        if let Some(relation) = non_empty(self.relation.as_deref()) {
            visitor.record_log(
                LogCategory::Info,
                &markup! { "Relation: " <Emphasis>{relation}</Emphasis> },
            )?;
        }

        Ok(())
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn message_with_detail_and_hint(issue: &PlPgSqlCheckIssue) -> MessageAndDescription {
    let mut message = MessageAndDescription::from(issue.message.clone());
    let mut description = issue.message.clone();

    if let Some(detail) = non_empty(issue.detail.as_deref()) {
        description.push_str("\n\nDetail: ");
        description.push_str(detail);
    }

    if let Some(hint) = non_empty(issue.hint.as_deref()) {
        description.push_str("\n\nHint: ");
        description.push_str(hint);
    }

    message.set_description(description);
    message
}

impl PlPgSqlCheckResult {
    /// The diagnostics of the issues in the function with the body `body`, with spans in the
    /// statement. `relation` is the table that a trigger function was checked for. The issues
    /// that a lint rule ports have the rule's category, see [`PlPgSqlCheckIssue::rule`].
    pub(crate) fn diagnostics(
        &self,
        body: &PlpgsqlBody<'_>,
        relation: Option<String>,
    ) -> Vec<PlPgSqlCheckDiagnostic> {
        self.issues
            .iter()
            .map(|issue| {
                let severity = match issue.level.as_str() {
                    "error" => Severity::Error,
                    "warning" => Severity::Warning,
                    "notice" => Severity::Hint,
                    _ => Severity::Information,
                };

                PlPgSqlCheckDiagnostic {
                    category: issue.rule().unwrap_or(category!("plpgsql_check")),
                    message: message_with_detail_and_hint(issue),
                    severity,
                    span: issue.span(body),
                    advices: PlPgSqlCheckAdvices {
                        code: issue.sql_state.clone(),
                        detail: issue.detail.clone(),
                        hint: issue.hint.clone(),
                        relation: relation.clone(),
                    },
                }
            })
            .collect()
    }
}

impl PlPgSqlCheckIssue {
    /// The lint rule that reports this issue without a database, by plpgsql_check's message
    /// ([`plpgsql_check_put_error`]): the rules ported from plpgsql_check, see
    /// `RuleSource::PlpgsqlCheck`. The issue gets the rule's category, so that the rule's
    /// suppressions apply to it. The workspace drops it where the settings explicitly turn the
    /// rule off, not where it is only off by default, and where the rule reported the same
    /// finding, see [`RuleSites`]. Each port of a plpgsql_check check adds its messages here.
    ///
    /// [`plpgsql_check_put_error`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/format.c#L577
    fn rule(&self) -> Option<&'static Category> {
        let message = self.message.as_str();
        match message {
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/stmtwalk.c#L1567
            "unreachable code" => Some(category!("lint/noUnreachableCode")),
            // The hint tells a conversion that costs from one that may fail.
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/assign.c#L298
            "target type is different type than source type" => match self.hint.as_deref() {
                Some("Hidden casting can be a performance issue.") => {
                    Some(category!("lint/noImplicitAssignmentCast"))
                }
                _ => Some(category!("lint/assignmentTypeMismatch")),
            },
            // A composite value returned as a number is converted like an assignment.
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2654
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2089
            "cannot assign scalar variable to composite target"
            | "cannot return composite value from function returning number" => {
                Some(category!("lint/assignmentTypeMismatch"))
            }
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2108
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2128
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/stmtwalk.c#L977
            "cannot return non-composite value from function returning composite type"
            | "structure of query does not match function result type"
            | "returned record type does not match expected record type"
            | "wrong result type supplied in RETURN NEXT"
            | "wrong record type supplied in RETURN NEXT" => {
                Some(category!("lint/plpgsqlReturnTypeMismatch"))
            }
            // `cannot cast composite value of "%s" type to a scalar value of "%s" type`
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/assign.c#L275
            _ if message.starts_with("cannot cast composite value of ") => {
                Some(category!("lint/assignmentTypeMismatch"))
            }
            // `record "%s" has no field "%s"`, and `record "%s" is not assigned yet`.
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/assign.c#L221
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/stmtwalk.c#L1010
            _ if message.starts_with("record \"") && message.contains("\" has no field \"") => {
                Some(category!("lint/unknownColumn"))
            }
            _ if message.starts_with("record \"")
                && (message.ends_with("\" is not assigned yet")
                    || message.ends_with("\" is not assigned to tuple structure")) =>
            {
                Some(category!("lint/noUnassignedRecord"))
            }
            // FOREACH, and a CALL argument for an output parameter.
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/typdesc.c#L466
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/typdesc.c#L115
            _ if message.starts_with("FOREACH expression must yield an array, not type ") => {
                Some(category!("lint/plpgsqlTypeMismatch"))
            }
            _ if message.starts_with("procedure parameter ")
                && message.ends_with(
                    " is an output parameter but corresponding argument is not writable",
                ) =>
            {
                Some(category!("lint/invalidCallArgument"))
            }
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2682
            // https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/assign.c#L655
            "too few attributes for target variables"
            | "too many attributes for target variables"
            | "too few attributes for composite variable"
            | "too many attributes for composite variable" => {
                Some(category!("lint/intoTargetMismatch"))
            }
            _ => None,
        }
    }

    /// The range of the issue in the statement that holds `body`.
    fn span(&self, body: &PlpgsqlBody<'_>) -> Option<TextRange> {
        let Some(stmt) = &self.statement else {
            // Errors that prevent compiling the function, e.g. syntax errors, have no statement.
            // Their query is the function body, and the position points at the offending token.
            if let Some(range) = self
                .query
                .as_ref()
                .filter(|query| query.text == body.value())
                .and_then(|query| {
                    let offset = offset_of_char_position(body.value(), query.position()?)?;
                    body.token_at(body.to_statement(TextRange::empty(offset)).start())
                })
            {
                return Some(range);
            }
            return body.content_range();
        };

        // The line number and the text come from the database. If they don't fit the body we have,
        // there is no span.
        let lineno = stmt.line_number.parse::<i32>().ok()?;
        match &self.query {
            Some(query) => {
                // The position is in the query, which is searched for from the statement's line.
                // plpgsql_check reports a problem of a default or a cursor query in a block's
                // `DECLARE` section on the line of the block, its `BEGIN`, which is after the
                // expression: the nearest line before it that has the expression.
                let expression = body.find_expression(&query.text, lineno).or_else(|| {
                    stmt.text
                        .eq_ignore_ascii_case("statement block")
                        .then(|| {
                            (1..lineno)
                                .rev()
                                .find_map(|line| body.find_expression(&query.text, line))
                        })
                        .flatten()
                })?;
                let offset = offset_of_char_position(&query.text, query.position()?)?;
                body.token_at(expression.range.start() + expression.offsets.to_source(offset))
            }
            None => body.statement_at(lineno, &stmt.text),
        }
    }
}

/// Where a lint rule that ports a check of plpgsql_check reports the finding that a
/// plpgsql_check diagnostic stands for, see [`PlPgSqlCheckIssue::rule`]: a finding of the rule in
/// one of these ranges is the same finding. plpgsql_check reports by line, and
///
/// - an issue without a line, like an unused parameter, covers the body (see
///   [`PlpgsqlBody::content_range`]); the rule may report it anywhere in the statement, like at
///   the parameter in the header.
/// - an issue on a statement's line is on that line, anywhere in the statement, which may go on
///   over more lines, like an unused argument of a `format()` call, or at the statement's
///   `<<label>>`, which is often on the line before it, like a shadowed label.
/// - an issue on a block's `BEGIN` line may be in the `DECLARE` section of the block, like a
///   problem of a default, see [`PLpgSqlFunction::declare_section_lines`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSites {
    /// Ranges of the statement.
    ranges: Vec<TextRange>,
}

impl RuleSites {
    /// The sites of a plpgsql_check diagnostic at `span` of a statement of length `statement`,
    /// whose PL/pgSQL body is `body`, and `function` its parse tree, if libpg_query parsed it.
    ///
    /// Cost: O(body) to locate the statements, and a backward scan of the body's tokens per
    /// labelled statement.
    pub fn of(
        span: TextRange,
        body: &PlpgsqlBody<'_>,
        function: Option<&PLpgSqlFunction>,
        statement: TextSize,
    ) -> Self {
        if Some(span) == body.content_range() {
            return Self {
                ranges: vec![TextRange::up_to(statement)],
            };
        }
        let Some((lineno, line)) = body
            .line_of(span.start())
            .and_then(|lineno| Some((lineno, body.line_range(lineno)?)))
        else {
            return Self { ranges: vec![span] };
        };
        let mut ranges = vec![line];
        let Some(function) = function else {
            return Self { ranges };
        };
        let declare_section = function
            .declare_section_lines(lineno)
            .and_then(|lines| Some(line.cover(body.line_range(*lines.start())?)));
        let locations = body.locate(function);
        let statements: Vec<_> = locations
            .statements
            .iter()
            .filter(|location| location.stmt.lineno() == lineno)
            .collect();
        let labels = function
            .action
            .iter()
            .filter(|block| block.lineno == lineno && !block.label.is_empty())
            .map(|block| block.label.as_str())
            .chain(
                statements
                    .iter()
                    .filter_map(|location| location.stmt.label()),
            )
            .filter_map(|label| body.label_before(line.end(), label));
        let statements = statements.iter().filter_map(|location| location.range);
        ranges.extend(declare_section.into_iter().chain(statements).chain(labels));
        Self { ranges }
    }

    /// Whether a finding at `finding` of the statement is at one of the sites.
    pub fn contains(&self, finding: TextRange) -> bool {
        self.ranges
            .iter()
            .any(|range| range.start() <= finding.end() && finding.start() <= range.end())
    }
}

impl Query {
    /// The position of the issue in the query, as a 1-based character position.
    fn position(&self) -> Option<usize> {
        self.position.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Query, Statement};

    /// A PL/pgSQL function with a `$$` body.
    struct Function {
        sql: String,
    }

    impl Function {
        fn new(body: &str) -> Self {
            Self {
                sql: format!("create function f() returns void language plpgsql as $${body}$$"),
            }
        }

        /// The diagnostics of `result` on the function, with the text of their spans.
        fn diagnostics(
            &self,
            result: &PlPgSqlCheckResult,
        ) -> Vec<(PlPgSqlCheckDiagnostic, Option<&str>)> {
            let ast = pgls_query::parse(&self.sql).unwrap().into_root().unwrap();
            let body = PlpgsqlBody::of(&ast, &self.sql).expect("a PL/pgSQL body");
            result
                .diagnostics(&body, None)
                .into_iter()
                .map(|diagnostic| {
                    let text = diagnostic.span.map(|span| &self.sql[span]);
                    (diagnostic, text)
                })
                .collect()
        }
    }

    fn diagnostic_span_for(fn_body: &str, query_text: &str, position: usize) -> String {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "error".to_string(),
                message: "column does not exist".to_string(),
                detail: None,
                hint: None,
                statement: Some(Statement {
                    line_number: "2".to_string(),
                    text: "RETURN QUERY".to_string(),
                }),
                query: Some(Query {
                    position: position.to_string(),
                    text: query_text.to_string(),
                }),
                sql_state: Some("42703".to_string()),
            }],
        };

        let function = Function::new(fn_body);
        let diagnostics = function.diagnostics(&result);
        diagnostics[0]
            .1
            .expect("expected diagnostic span")
            .to_string()
    }

    /// The text of the span of an issue of a statement without a query.
    fn statement_span_for(fn_body: &str, line_number: &str, text: &str) -> Option<String> {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "warning".to_string(),
                message: "unused variable".to_string(),
                detail: None,
                hint: None,
                statement: Some(Statement {
                    line_number: line_number.to_string(),
                    text: text.to_string(),
                }),
                query: None,
                sql_state: None,
            }],
        };
        let function = Function::new(fn_body);
        let diagnostics = function.diagnostics(&result);
        diagnostics[0].1.map(str::to_string)
    }

    #[test]
    fn maps_statements_on_lines_with_crlf_and_non_ascii_text() {
        let fn_body = "BEGIN\r\n  x := 'é';\r\n  PERFORM 1;\r\nEND";
        assert_eq!(
            statement_span_for(fn_body, "3", "PERFORM").as_deref(),
            Some("PERFORM 1;")
        );
        // `İ` gets longer when lowercased.
        let fn_body = "BEGIN\n  İ PERFORM 1;\nEND";
        assert_eq!(
            statement_span_for(fn_body, "2", "perform").as_deref(),
            Some("PERFORM 1;")
        );
    }

    #[test]
    fn ignores_line_numbers_that_are_not_in_the_body() {
        let fn_body = "BEGIN\n  PERFORM 1;\nEND";
        for line_number in ["0", "-1", "unknown", "4"] {
            assert_eq!(
                statement_span_for(fn_body, line_number, "PERFORM"),
                None,
                "{line_number}"
            );
        }
    }

    #[test]
    fn a_statement_without_a_valid_line_number_has_no_span() {
        for line_number in ["", "unknown", "0"] {
            let result = PlPgSqlCheckResult {
                issues: vec![PlPgSqlCheckIssue {
                    level: "error".to_string(),
                    message: "column does not exist".to_string(),
                    detail: None,
                    hint: None,
                    statement: Some(Statement {
                        line_number: line_number.to_string(),
                        text: "RETURN".to_string(),
                    }),
                    query: None,
                    sql_state: Some("42703".to_string()),
                }],
            };

            let function = Function::new("BEGIN\n  RETURN 1;\nEND");
            let diagnostics = function.diagnostics(&result);

            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].0.span, None, "line number {line_number:?}");
        }
    }

    #[test]
    fn ignores_a_query_position_that_is_not_a_number() {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "error".to_string(),
                message: "column does not exist".to_string(),
                detail: None,
                hint: None,
                statement: Some(Statement {
                    line_number: "2".to_string(),
                    text: "SQL statement".to_string(),
                }),
                query: Some(Query {
                    position: "unknown".to_string(),
                    text: "SELECT 1".to_string(),
                }),
                sql_state: None,
            }],
        };
        let function = Function::new("BEGIN\n  SELECT 1;\nEND");
        let diagnostics = function.diagnostics(&result);
        assert_eq!(diagnostics[0].0.span, None);
    }

    #[test]
    fn maps_query_span_of_perform_and_into() {
        // plpgsql_check reports the query of the expression, where `PERFORM` is `SELECT` and the
        // `INTO` target is blanked.
        let fn_body = "\nBEGIN\n  PERFORM missing_column FROM t;\nEND";
        assert_eq!(
            diagnostic_span_for(fn_body, "SELECT missing_column FROM t", 8),
            "missing_column"
        );
        let fn_body = "\nBEGIN\n  SELECT a INTO x FROM missing_table;\nEND";
        assert_eq!(
            diagnostic_span_for(fn_body, "SELECT a        FROM missing_table", 22),
            "missing_table"
        );
    }

    #[test]
    fn maps_query_span_when_multibyte_comment_precedes_query() {
        let query = "SELECT missing_column FROM t";
        let fn_body = format!("BEGIN\n  RETURN QUERY\n    -- prüfen\n    {query};\nEND");

        assert_eq!(diagnostic_span_for(&fn_body, query, 8), "missing_column");
    }

    #[test]
    fn maps_query_position_as_character_offset() {
        let query = "SELECT 'prüfen', missing_column FROM t";
        let fn_body = format!("BEGIN\n  RETURN QUERY {query};\nEND");
        let position = query
            .chars()
            .position(|ch| ch == 'm')
            .expect("query should contain target column")
            + 1;

        assert_eq!(
            diagnostic_span_for(&fn_body, query, position),
            "missing_column"
        );
    }

    fn compile_error_span_for(fn_body: &str, position: usize) -> String {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "error".to_string(),
                message: "syntax error".to_string(),
                detail: None,
                hint: None,
                statement: None,
                query: Some(Query {
                    position: position.to_string(),
                    text: fn_body.to_string(),
                }),
                sql_state: Some("42601".to_string()),
            }],
        };

        let function = Function::new(fn_body);
        let diagnostics = function.diagnostics(&result);
        diagnostics[0]
            .1
            .expect("expected diagnostic span")
            .to_string()
    }

    #[test]
    fn maps_compile_error_to_the_token_at_its_position() {
        let fn_body = "\nbegin\n  perform 'prüfen';\n  retrun;\nend;\n";
        let position = fn_body
            .find("retrun")
            .map(|byte| fn_body[..byte].chars().count() + 1)
            .unwrap();

        assert_eq!(compile_error_span_for(fn_body, position), "retrun");
    }

    #[test]
    fn maps_compile_error_at_a_delimiter_to_the_delimiter() {
        let fn_body = "\nbegin\n  if true then\n    perform 1;\nend;\n";

        // plpgsql_check reports `syntax error at or near ";"` at the semicolon after `end`
        assert_eq!(compile_error_span_for(fn_body, 41), ";");
    }

    #[test]
    fn maps_compile_error_at_end_of_input_to_the_body() {
        let fn_body = "\nbegin\n  perform 1;\n";
        let position = fn_body.chars().count() + 1;

        assert_eq!(
            compile_error_span_for(fn_body, position),
            "begin\n  perform 1;"
        );
    }

    #[test]
    fn omits_empty_detail_and_hint_from_description() {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "error".to_string(),
                message: "column does not exist".to_string(),
                detail: Some("   ".to_string()),
                hint: None,
                statement: None,
                query: None,
                sql_state: None,
            }],
        };

        let function = Function::new("BEGIN\nEND");
        let diagnostics = function.diagnostics(&result);

        assert_eq!(
            pgls_diagnostics::PrintDescription(&diagnostics[0].0).to_string(),
            "column does not exist"
        );
    }

    #[test]
    fn includes_detail_and_hint_in_description_and_advices() {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "error".to_string(),
                message: "cannot cast type text to uuid".to_string(),
                detail: Some("Input has to match the uuid format.".to_string()),
                hint: Some("Use gen_random_uuid() or validate the input first.".to_string()),
                statement: None,
                query: None,
                sql_state: Some("42846".to_string()),
            }],
        };

        let function = Function::new("BEGIN\nEND");
        let diagnostics = function.diagnostics(&result);
        let diagnostic = &diagnostics[0].0;

        assert_eq!(
            pgls_diagnostics::PrintDescription(diagnostic).to_string(),
            "cannot cast type text to uuid\n\nDetail: Input has to match the uuid format.\n\nHint: Use gen_random_uuid() or validate the input first."
        );
        assert_eq!(
            diagnostic.advices.detail.as_deref(),
            Some("Input has to match the uuid format.")
        );
        assert_eq!(
            diagnostic.advices.hint.as_deref(),
            Some("Use gen_random_uuid() or validate the input first.")
        );
    }

    /// The issues that a lint rule ports have the rule's category.
    #[test]
    fn issues_of_lint_rules_are_relabelled() {
        let issue = |message: &str| PlPgSqlCheckIssue {
            level: "warning extra".to_string(),
            message: message.to_string(),
            detail: None,
            hint: None,
            statement: Some(Statement {
                line_number: "3".to_string(),
                text: "RETURN".to_string(),
            }),
            query: None,
            sql_state: Some("00000".to_string()),
        };
        let result = PlPgSqlCheckResult {
            issues: vec![issue("unreachable code"), issue("unused variable \"x\"")],
        };
        let sql = "create function f() returns int language plpgsql as $$begin\n return 1;\n return 2;\nend$$";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).unwrap();
        let categories: Vec<_> = result
            .diagnostics(&body, None)
            .iter()
            .map(|diagnostic| diagnostic.category.name())
            .collect();
        assert_eq!(categories, ["lint/noUnreachableCode", "plpgsql_check"]);
    }

    /// plpgsql_check's warnings on assignments are the findings of two rules, by their hint, and
    /// its errors on types those of the type rules.
    #[test]
    fn assignment_casts_are_relabelled_by_their_hint() {
        let issue = |message: &str, hint: Option<&str>| PlPgSqlCheckIssue {
            level: "warning".to_string(),
            message: message.to_string(),
            detail: None,
            hint: hint.map(str::to_string),
            statement: Some(Statement {
                line_number: "2".to_string(),
                text: "assignment".to_string(),
            }),
            query: None,
            sql_state: Some("42804".to_string()),
        };
        let different = "target type is different type than source type";
        let result = PlPgSqlCheckResult {
            issues: vec![
                issue(
                    different,
                    Some("Hidden casting can be a performance issue."),
                ),
                issue(
                    different,
                    Some(
                        "The input expression type does not have an assignment cast to the target type.",
                    ),
                ),
                issue(
                    "cannot cast composite value of \"t\" type to a scalar value of \"integer\" type",
                    None,
                ),
                issue("too few attributes for target variables", None),
                issue(
                    "structure of query does not match function result type",
                    None,
                ),
                issue("record \"r\" has no field \"x\"", None),
                issue("record \"r\" is not assigned yet", None),
                issue(
                    "FOREACH expression must yield an array, not type integer",
                    None,
                ),
                issue(
                    "procedure parameter \"b\" is an output parameter but corresponding argument is not writable",
                    None,
                ),
            ],
        };
        let sql = "create function f() returns int language plpgsql as $$declare x int;\nbegin x := 1;\n return x;\nend$$";
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, sql).unwrap();
        let categories: Vec<_> = result
            .diagnostics(&body, None)
            .iter()
            .map(|diagnostic| diagnostic.category.name())
            .collect();
        assert_eq!(
            categories,
            [
                "lint/noImplicitAssignmentCast",
                "lint/assignmentTypeMismatch",
                "lint/assignmentTypeMismatch",
                "lint/intoTargetMismatch",
                "lint/plpgsqlReturnTypeMismatch",
                "lint/unknownColumn",
                "lint/noUnassignedRecord",
                "lint/plpgsqlTypeMismatch",
                "lint/invalidCallArgument"
            ]
        );
    }

    /// plpgsql_check reports a problem of a default on the line of its block's `BEGIN`, with the
    /// default's query.
    #[test]
    fn maps_the_query_of_a_default_above_its_block() {
        let result = PlPgSqlCheckResult {
            issues: vec![PlPgSqlCheckIssue {
                level: "warning extra".to_string(),
                message: "the expression has a label".to_string(),
                detail: None,
                hint: None,
                statement: Some(Statement {
                    line_number: "4".to_string(),
                    text: "statement block".to_string(),
                }),
                query: Some(Query {
                    position: "1".to_string(),
                    text: "10 x".to_string(),
                }),
                sql_state: Some("42601".to_string()),
            }],
        };
        let function = Function::new("\nDECLARE\n  v int := 10 x;\nBEGIN\n  RETURN;\nEND");
        assert_eq!(function.diagnostics(&result)[0].1, Some("10"));
    }
}
