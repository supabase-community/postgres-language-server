use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::{Lookup, OperatorKind};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_query::protobuf::{FuncCall, Token};
use pgls_query::{FormatErrorKind, FormatString, NodeRef, QualifiedName};
use pgls_text_size::{TextRange, TextSize};

declare_lint_rule! {
    /// A `format()` call whose format string Postgres rejects.
    ///
    /// Postgres reads the format string each time the call runs, and raises an error for a `%`
    /// that starts no valid specifier, like `%d` or a `%` at the end, for argument position `0`,
    /// for numbers that don't fit an integer, and for a specifier that reads an argument the
    /// call doesn't pass. Only `%s`, `%I` and `%L` are specifiers; `%%` is a single `%`.
    ///
    /// The rule checks calls whose format string is a string literal, also with a `COLLATE` or
    /// concatenated from literals with `||`, in every statement and in PL/pgSQL bodies. With
    /// `VARIADIC`, the arguments are the elements of an `ARRAY[...]` of constants; for any other
    /// array, the number of arguments is unknown, so only the string itself is checked. A
    /// function named `format` in another schema of the search path may be called instead of
    /// Postgres' one, so the rule skips unqualified calls if the catalog has one, and the same
    /// holds for format strings concatenated with an `||` operator.
    ///
    /// Port of the parser of Postgres' [`text_format`], as plpgsql_check checks it.
    ///
    /// [`text_format`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5899
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// select format('delete from %I where id = %d', 'users', 1);
    /// ```
    ///
    /// ```sql,expect_diagnostic
    /// select format('%s and %s', 'a');
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select format('delete from %I where id = %L', 'users', 1);
    /// ```
    ///
    pub InvalidFormatString {
        version: "next",
        name: "invalidFormatString",
        severity: Severity::Error,
        recommended: true,
        sources: &[
            RuleSource::PlpgsqlCheck("format-too-few-args"),
            RuleSource::PlpgsqlCheck("format-unterminated"),
            RuleSource::PlpgsqlCheck("format-bad-specifier"),
            RuleSource::PlpgsqlCheck("format-arg-zero"),
            RuleSource::PlpgsqlCheck("format-width-dollar"),
            RuleSource::PlpgsqlCheck("format-out-of-range"),
        ],
    }
}

impl LinterRule for InvalidFormatString {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        FormatCall::all(ctx)
            .into_iter()
            .filter_map(|call| {
                let error = call.format.check(call.arguments).error?;
                let specifier = call
                    .format
                    .text()
                    .get(error.specifier.clone())
                    .unwrap_or_default();
                let message = match error.kind {
                    FormatErrorKind::Unterminated => markup! {
                        "Unterminated format() specifier "<Emphasis>{specifier}</Emphasis>"."
                    }
                    .to_owned(),
                    FormatErrorKind::UnrecognizedType(_) => markup! {
                        "Unrecognized format() specifier "<Emphasis>{specifier}</Emphasis>"."
                    }
                    .to_owned(),
                    FormatErrorKind::ArgumentZero => markup! {
                        "format() specifier "<Emphasis>{specifier}</Emphasis>" names argument 0, but arguments are numbered from 1."
                    }
                    .to_owned(),
                    FormatErrorKind::WidthPositionWithoutDollar => markup! {
                        "The width argument position of format() specifier "<Emphasis>{specifier}</Emphasis>" must end with $."
                    }
                    .to_owned(),
                    FormatErrorKind::NumberOutOfRange => markup! {
                        "The number in format() specifier "<Emphasis>{specifier}</Emphasis>" is out of range."
                    }
                    .to_owned(),
                    FormatErrorKind::TooFewArguments(argument) => {
                        let passed = call.arguments.unwrap_or_default();
                        markup! {
                            "Too few arguments for format(): specifier "<Emphasis>{specifier}</Emphasis>" reads argument "{argument}", but the call passes "{passed}"."
                        }
                        .to_owned()
                    }
                };
                let note = match error.kind {
                    FormatErrorKind::Unterminated | FormatErrorKind::UnrecognizedType(_) => {
                        "The specifiers are %s, %I and %L. For a single %, write %%."
                    }
                    FormatErrorKind::TooFewArguments(_) => {
                        "Pass an argument for each specifier."
                    }
                    _ => "Specifiers look like %s, %2$s, %-10s or %*s.",
                };
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        call.specifier_range(error.specifier),
                        message,
                    )
                    .detail(None, "Postgres raises an error when it runs the call.")
                    .note(note),
                )
            })
            .collect()
    }
}

/// A call of Postgres' `format()` whose format string is a string literal, see
/// [`FuncCall::format_string`].
pub(crate) struct FormatCall<'a> {
    pub(crate) format: FormatString<'a>,
    /// The number of arguments after the format string, see [`FuncCall::format_arguments`];
    /// `None` for a `VARIADIC` array whose elements aren't known.
    pub(crate) arguments: Option<usize>,
    /// The ranges of the format string and the arguments after it, the elements of a `VARIADIC`
    /// array, if the statement text is known.
    ranges: Option<Vec<TextRange>>,
    /// The range of the function name, if the statement text is known.
    name: Option<TextRange>,
    /// The text of the format string literal, to point into it.
    literal: Option<&'a str>,
}

impl<'a> FormatCall<'a> {
    /// The calls in the statement.
    ///
    /// Cost: one walk over the statement, a catalog lookup of `format` and a token scan of
    /// the statement if it has such a call, and a lookup of `||` if a format string is a
    /// concatenation.
    pub(crate) fn all<R: LinterRule + 'static>(ctx: &'a LinterRuleContext<'_, R>) -> Vec<Self> {
        let calls: Vec<(&FuncCall, FormatString)> = ctx
            .stmt()
            .iter()
            .filter_map(|node| match node {
                NodeRef::FuncCall(call) => Some((call, call.format_string()?)),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return Vec::new();
        }

        // Overload resolution considers every schema of the search path, so a `format` of
        // another schema may match the arguments better than Postgres' `format(text, variadic
        // "any")`.
        let shadowed = ctx
            .session()
            .search_path()
            .iter()
            .filter(|schema| *schema != "pg_catalog")
            .any(|schema| {
                matches!(
                    ctx.catalog().functions(Some(schema), "format", &[]),
                    Lookup::Found(_)
                )
            });
        // The same for an `||` of another schema, which may also take the place of Postgres' one
        // for text. An operator that the file creates isn't in the snapshot, but makes the
        // candidates incomplete.
        let concatenation_shadowed = calls.iter().any(|(_, format)| format.literal().is_none())
            && {
                let candidates = ctx.catalog().operator_candidates(
                    None,
                    "||",
                    OperatorKind::Infix,
                    ctx.session().search_path(),
                );
                candidates
                    .items
                    .iter()
                    .any(|operator| operator.schema != "pg_catalog")
                    || (!candidates.items.is_empty() && !candidates.complete)
            };
        let tokens = ctx.tokens();

        calls
            .into_iter()
            .filter(|(call, format)| {
                let qualified =
                    QualifiedName::of(&call.funcname).is_some_and(|name| name.schema.is_some());
                (!shadowed || qualified) && !(concatenation_shadowed && format.literal().is_none())
            })
            .map(|(call, format)| {
                let arguments = call.format_arguments();
                let name = tokens.and_then(|tokens| tokens.at(call.location));
                let ranges = tokens.zip(name).and_then(|(tokens, name)| {
                    let open = (name..)
                        .map_while(|index| Some((index, tokens.kind(index)?)))
                        .find(|(_, kind)| *kind == Token::Ascii40)?
                        .0;
                    let mut ranges = tokens
                        .list_elements(open + 1, tokens.closing_paren(open)?)
                        .filter(|ranges| ranges.len() == call.args.len())?;
                    if let (true, Some(elements)) = (call.func_variadic, arguments) {
                        // The elements between the brackets after `ARRAY`, which are constants.
                        let element_ranges = match call.args.last()?.node.as_ref()? {
                            NodeEnum::AArrayExpr(array) => tokens.at(array.location),
                            _ => None,
                        }
                        .and_then(|array| {
                            let open = array + 1;
                            let close = (open..)
                                .map_while(|index| Some((index, tokens.kind(index)?)))
                                .find(|(_, kind)| *kind == Token::Ascii93)?
                                .0;
                            tokens.list_elements(open + 1, close)
                        })
                        .filter(|element_ranges| element_ranges.len() == elements.len());
                        ranges.truncate(1);
                        ranges.extend(element_ranges.into_iter().flatten());
                    }
                    Some(ranges)
                });
                let literal = format.literal().and(tokens.zip(ranges.as_ref())).and_then(
                    |(tokens, ranges)| {
                        let start =
                            tokens.at(i32::try_from(u32::from(ranges.first()?.start())).ok()?)?;
                        (tokens.kind(start)? == Token::Sconst).then(|| tokens.text(start))
                    },
                );
                FormatCall {
                    format,
                    arguments: arguments.map(<[_]>::len),
                    ranges,
                    name: tokens.zip(name).map(|(tokens, name)| tokens.range(name)),
                    literal,
                }
            })
            .collect()
    }

    /// The range of the argument at `index` after the format string, counted from 0, or of the
    /// function name.
    pub(crate) fn argument_range(&self, index: usize) -> Option<TextRange> {
        self.ranges
            .as_ref()
            .and_then(|ranges| ranges.get(index + 1).copied())
            .or(self.name)
    }

    /// The range of the bytes `specifier` of the format string, if the literal spells the
    /// string as is, like `'%s'` or `$$%s$$`. Otherwise, like with `''` or escapes, the range of
    /// the format string, or of the function name.
    fn specifier_range(&self, specifier: std::ops::Range<usize>) -> Option<TextRange> {
        let format = self
            .ranges
            .as_ref()
            .and_then(|ranges| ranges.first().copied());
        let inner = self.literal.zip(format).and_then(|(literal, format)| {
            let text = self.format.text();
            // Not `E'...'`, whose delimiters differ.
            if !literal.starts_with(['\'', '$']) {
                return None;
            }
            let delimiter = literal.len().checked_sub(text.len())? / 2;
            if literal.get(delimiter..delimiter + text.len())? != text {
                return None;
            }
            let start = format.start() + TextSize::try_from(delimiter + specifier.start).ok()?;
            Some(TextRange::at(
                start,
                TextSize::try_from(specifier.len()).ok()?,
            ))
        });
        inner.or(format).or(self.name)
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "invalidFormatString", sql)
    }

    #[test]
    fn points_at_the_specifier() {
        assert_eq!(spans("select format('a %s b %d c', 1)"), ["%d"]);
        assert_eq!(spans("select format($f$ %s $f$)"), ["%s"]);
        assert_eq!(
            spans("select pg_catalog.format('%1$s %3$s', 1, 2)"),
            ["%3$s"]
        );
        assert_eq!(spans("select format('100%')"), ["%"]);
        assert_eq!(spans("select format('%d'::text, 1)"), ["%d"]);
        assert_eq!(spans("select format('%d' collate \"C\", 1)"), ["%d"]);
        assert_eq!(spans("select format('%s %s', variadic array['a'])"), ["%s"]);
    }

    #[test]
    fn points_at_the_format_string_if_it_is_a_concatenation() {
        assert_eq!(spans("select format('%s' || ' %d', 1)"), ["'%s' || ' %d'"]);
        assert_eq!(spans("select format('%d' || '', 1)"), ["'%d' || ''"]);
    }

    #[test]
    fn points_at_the_literal_if_it_spells_the_string_differently() {
        assert_eq!(spans("select format('it''s %d', 1)"), ["'it''s %d'"]);
        assert_eq!(spans("select format(E'\\t%d', 1)"), ["E'\\t%d'"]);
        assert_eq!(spans("select format(U&'%d', 1)"), ["U&'%d'"]);
    }
}
