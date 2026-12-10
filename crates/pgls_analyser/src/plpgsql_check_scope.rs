use pgls_analyse::PlpgsqlCheckSwitches;
use pgls_query::protobuf::{PLpgSqlStmtBlock, p_lpg_sql_stmt::Node};
use pgls_text_size::{TextRange, TextSize};

use crate::PlpgsqlFunctionContext;

/// A range where the pragmas or the in-comment options of plpgsql_check turn some of its checks
/// off, and with them the lint rules that port them: the suppressions of code written for
/// plpgsql_check, see [`PlpgsqlCheckSwitches`].
///
/// Like plpgsql_check ([`check_stmts`]), a pragma `PERFORM plpgsql_check_pragma('disable:…')`
/// holds from its statement to the end of its list of statements, like the branch of an `IF`, or
/// to the next pragma in the list; a pragma in the default of a variable, like
/// `aux int := plpgsql_check_pragma('…')`, from the variable to the end of its block; and the
/// in-comment options hold for the whole function, its header included. The scopes of a
/// function nest, and a diagnostic takes the switches of the innermost scope that contains it.
/// Unlike plpgsql_check, which reports unused variables after its walk, a pragma also covers
/// the declarations of the blocks after it.
///
/// [`check_stmts`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/stmtwalk.c#L1529
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlCheckScope {
    /// The range in the file, or in the statement until the analyser moves it into the file.
    pub range: TextRange,
    pub switches: PlpgsqlCheckSwitches,
}

/// Where a pragma holds until the next one: the list of statements whose first statement is
/// at an index of [`PLpgSQLFunction::statements`], or the `DECLARE` section of a block, the
/// function's (`None`) or a nested one at an index of the statements.
///
/// [`PLpgSQLFunction::statements`]: pgls_query::protobuf::PLpgSqlFunction::statements
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    List(usize),
    Declarations(Option<usize>),
}

/// A pragma of a function, where it starts to hold and where its group ends.
struct Pragma {
    group: Group,
    range: TextRange,
    pragmas: Vec<String>,
}

impl PlpgsqlCheckScope {
    /// The tag of the in-comment options of plpgsql_check.
    const OPTIONS_TAG: &str = "@plpgsql_check_options:";

    /// Whether the text of a statement may have pragmas or in-comment options, so that
    /// [`Self::of`] may find scopes in it. Most functions have none and need no further work.
    ///
    /// Cost: one scan of the text.
    pub(crate) fn mentioned_in(sql: &str) -> bool {
        sql.as_bytes()
            .windows("pragma".len())
            .any(|word| word.eq_ignore_ascii_case(b"pragma"))
            || sql.contains(Self::OPTIONS_TAG)
    }

    /// The scopes of the function, with ranges in its statement, which is `len` long, in the
    /// order in which they start. Empty if it has no pragma and no in-comment option that turns a
    /// check off.
    ///
    /// Cost: a scan of the comments of the body, a parse of each `PERFORM` and default that
    /// mentions `pragma`, and, if there is a pragma, the locations of the statements, where they
    /// end and the lists they are in (O(body)), and O(1) amortized per pragma.
    pub(crate) fn of(plpgsql: &PlpgsqlFunctionContext<'_>, len: TextSize) -> Vec<Self> {
        let Some(body) = plpgsql.body() else {
            return Vec::new();
        };
        let mut options = PlpgsqlCheckSwitches::default();
        options.apply_options(
            body.comments()
                .filter(|comment| comment.contains(Self::OPTIONS_TAG)),
        );
        let mut scopes = Vec::new();
        if options.any_off() {
            scopes.push(Self {
                range: TextRange::up_to(len),
                switches: options,
            });
        }
        // The scopes that contain the current pragma, innermost last, each with its group. The
        // scopes nest, and the pragmas come in source order.
        let mut open: Vec<(Option<Group>, usize)> = Vec::new();
        if let Some(index) = scopes.len().checked_sub(1) {
            open.push((None, index));
        }
        for pragma in Self::pragmas(plpgsql) {
            while open.last().is_some_and(|(_, index)| {
                scopes
                    .get(*index)
                    .is_none_or(|scope| scope.range.end() <= pragma.range.start())
            }) {
                open.pop();
            }
            // A later pragma of a group ends the scope of the one before it, and starts from its
            // switches; otherwise the pragma starts from those of the innermost scope around it.
            let mut switches = options;
            if let Some((group, index)) = open.last().copied()
                && let Some(around) = scopes.get_mut(index)
            {
                switches = around.switches;
                if group == Some(pragma.group) {
                    around.range = TextRange::new(around.range.start(), pragma.range.start());
                    open.pop();
                }
            }
            for text in &pragma.pragmas {
                switches.apply_pragma(text);
            }
            open.push((Some(pragma.group), scopes.len()));
            scopes.push(Self {
                range: pragma.range,
                switches,
            });
        }
        scopes
    }

    /// The pragmas of the function, in source order, each in the range from where it starts to
    /// hold to the end of its group. Pragmas whose group's end isn't known are left out.
    fn pragmas(plpgsql: &PlpgsqlFunctionContext<'_>) -> Vec<Pragma> {
        let function = plpgsql.function();
        let found: Vec<(usize, Vec<String>)> = function
            .statements()
            .enumerate()
            .filter_map(|(index, stmt)| Some((index, stmt.plpgsql_check_pragmas()?)))
            .collect();
        let nested = function
            .statements()
            .enumerate()
            .filter_map(|(index, stmt)| match &stmt.node {
                Some(Node::StmtBlock(block)) => Some((Some(index), block)),
                _ => None,
            });
        let blocks = function
            .action
            .iter()
            .map(|block| (None, block))
            .chain(nested);
        let mut declarations: Vec<(Option<usize>, usize, Vec<String>)> = Vec::new();
        for (block, PLpgSqlStmtBlock { initvarnos, .. }) in blocks {
            for dno in initvarnos
                .iter()
                .filter_map(|dno| usize::try_from(*dno).ok())
            {
                let Some(datum) = function.datums.get(dno) else {
                    continue;
                };
                if let Some(pragmas) = datum
                    .expressions()
                    .into_iter()
                    .find_map(|expr| expr.plpgsql_check_pragmas(false))
                {
                    declarations.push((block, dno, pragmas));
                }
            }
        }
        if found.is_empty() && declarations.is_empty() {
            return Vec::new();
        }

        let (Some(body), Some(locations)) = (plpgsql.body(), plpgsql.locations()) else {
            return Vec::new();
        };
        let ends = body.statement_ends(function, locations);
        // The first statement of the list of each statement, which names the list, and where each
        // list ends: at its last statement with a known end. A statement comes after the one
        // before it in its list, so one pass in order finds them.
        let flow = &plpgsql.flow().statements;
        let mut firsts: Vec<usize> = Vec::with_capacity(flow.len());
        let mut list_ends: Vec<Option<TextSize>> = vec![None; flow.len()];
        for (index, statement) in flow.iter().enumerate() {
            let first = statement
                .previous
                .and_then(|previous| firsts.get(previous).copied())
                .unwrap_or(index);
            firsts.push(first);
            if let Some(list_end) = list_ends.get_mut(first) {
                *list_end = (*list_end).max(ends.get(index).copied().flatten());
            }
        }
        let statement_start = |index: usize| {
            locations
                .statements
                .get(index)
                .and_then(|location| location.range)
                .map(TextRange::start)
        };

        let mut pragmas = Vec::new();
        for (index, texts) in found {
            let first = firsts.get(index).copied().unwrap_or(index);
            let end = list_ends.get(first).copied().flatten();
            if let (Some(start), Some(end)) = (statement_start(index), end) {
                pragmas.push(Pragma {
                    group: Group::List(first),
                    range: TextRange::new(start, end.max(start)),
                    pragmas: texts,
                });
            }
        }
        for (block, dno, texts) in declarations {
            let start = locations
                .variables
                .get(dno)
                .and_then(|variable| variable.name)
                .map(TextRange::start);
            let end = match block {
                Some(index) => ends.get(index).copied().flatten(),
                None => body.content_range().map(TextRange::end),
            };
            if let (Some(start), Some(end)) = (start, end) {
                pragmas.push(Pragma {
                    group: Group::Declarations(block),
                    range: TextRange::new(start, end.max(start)),
                    pragmas: texts,
                });
            }
        }
        pragmas.sort_by_key(|pragma| pragma.range.start());
        pragmas
    }
}

#[cfg(test)]
mod tests {
    use pgls_analyse::{AnalysisFilter, PlpgsqlCheckSwitch, RuleFilter};

    use crate::{AnalysableStatement, Analyser, AnalyserConfig, AnalyserParams, LinterOptions};

    /// The text of each scope of the statements of `sql`, without its first line if it spans
    /// several, and the switches that are off in it.
    fn scopes(sql: &str) -> Vec<(String, Vec<&'static str>)> {
        let rule_filter = RuleFilter::Rule("correctness", "noUnreachableCode");
        let options = LinterOptions::default();
        let analyser = Analyser::new(AnalyserConfig {
            options: &options,
            filter: AnalysisFilter {
                enabled_rules: Some(std::slice::from_ref(&rule_filter)),
                ..Default::default()
            },
        });
        let stmts = pgls_statement_splitter::split(sql)
            .ranges
            .into_iter()
            .map(|range| {
                let text = &sql[range];
                let root = pgls_query::parse(text).unwrap().into_root().unwrap();
                AnalysableStatement::new(root, range).with_sql(text)
            })
            .collect();
        analyser
            .analyse(AnalyserParams {
                stmts,
                ..Default::default()
            })
            .plpgsql_check_scopes
            .iter()
            .map(|scope| {
                let off = if scope.switches.turn_off(None) {
                    vec![PlpgsqlCheckSwitch::Check.name()]
                } else {
                    [
                        PlpgsqlCheckSwitch::OtherWarnings,
                        PlpgsqlCheckSwitch::ExtraWarnings,
                        PlpgsqlCheckSwitch::PerformanceWarnings,
                    ]
                    .into_iter()
                    .filter(|switch| scope.switches.turn_off(Some(*switch)))
                    .map(PlpgsqlCheckSwitch::name)
                    .collect()
                };
                let text = sql[scope.range].trim();
                (
                    text.lines().map(str::trim).collect::<Vec<_>>().join(" "),
                    off,
                )
            })
            .collect()
    }

    fn owned(scopes: &[(&str, &[&'static str])]) -> Vec<(String, Vec<&'static str>)> {
        scopes
            .iter()
            .map(|(text, off)| (text.to_string(), off.to_vec()))
            .collect()
    }

    #[test]
    fn a_pragma_holds_to_the_end_of_its_list() {
        assert_eq!(
            scopes(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  a := 1;
                  perform plpgsql_check_pragma('disable:extra_warnings');
                  if a > 0 then
                    a := 2;
                  end if;
                  return a;
                end $$;"
            ),
            owned(&[(
                "perform plpgsql_check_pragma('disable:extra_warnings'); if a > 0 then a := 2; end if; return a;",
                &["extra_warnings"]
            )])
        );
    }

    #[test]
    fn a_pragma_in_a_branch_ends_with_the_branch() {
        assert_eq!(
            scopes(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  if a > 0 then
                    perform 'PRAGMA: disable:check';
                    a := 2;
                  else
                    a := 3;
                  end if;
                  return a;
                end $$;"
            ),
            owned(&[("perform 'PRAGMA: disable:check'; a := 2;", &["check"])])
        );
    }

    #[test]
    fn a_pragma_in_a_nested_block_ends_with_the_block() {
        assert_eq!(
            scopes(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  begin
                    perform plpgsql_check_pragma('disable:other_warnings', 'disable:extra_warnings');
                    a := 2;
                  exception when others then
                    a := 3;
                  end;
                  return a;
                end $$;"
            ),
            owned(&[(
                "perform plpgsql_check_pragma('disable:other_warnings', 'disable:extra_warnings'); a := 2;",
                &["other_warnings", "extra_warnings"]
            )])
        );
    }

    #[test]
    fn a_later_pragma_of_the_list_ends_the_scope_and_nested_ones_inherit() {
        assert_eq!(
            scopes(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  perform plpgsql_check_pragma('disable:check');
                  loop
                    perform plpgsql_check_pragma('disable:extra_warnings', 'enable:check');
                    exit;
                  end loop;
                  perform plpgsql_check_pragma('enable:check');
                  return a;
                end $$;"
            ),
            owned(&[
                (
                    "perform plpgsql_check_pragma('disable:check'); loop perform plpgsql_check_pragma('disable:extra_warnings', 'enable:check'); exit; end loop;",
                    &["check"]
                ),
                (
                    "perform plpgsql_check_pragma('disable:extra_warnings', 'enable:check'); exit;",
                    &["extra_warnings"]
                ),
                (
                    "perform plpgsql_check_pragma('enable:check'); return a;",
                    &[]
                ),
            ])
        );
    }

    #[test]
    fn a_pragma_in_a_default_holds_to_the_end_of_its_block() {
        assert_eq!(
            scopes(
                "create function f() returns int language plpgsql as $$
                declare
                  a int := 1;
                  aux int := plpgsql_check_pragma('disable:extra_warnings');
                begin
                  declare
                    b int := plpgsql_check_pragma('disable:other_warnings');
                  begin
                    return b;
                  end;
                end $$;"
            ),
            owned(&[
                (
                    "aux int := plpgsql_check_pragma('disable:extra_warnings'); begin declare b int := plpgsql_check_pragma('disable:other_warnings'); begin return b; end; end",
                    &["extra_warnings"]
                ),
                (
                    "b int := plpgsql_check_pragma('disable:other_warnings'); begin return b; end;",
                    &["other_warnings", "extra_warnings"]
                ),
            ])
        );
    }

    #[test]
    fn in_comment_options_hold_for_the_whole_function() {
        assert_eq!(
            scopes(
                "create function f() returns int language plpgsql as $$
                begin
                  -- @plpgsql_check_options: extra_warnings = false
                  perform plpgsql_check_pragma('disable:performance_warnings');
                  return 1;
                end $$;"
            ),
            owned(&[
                (
                    "create function f() returns int language plpgsql as $$ begin -- @plpgsql_check_options: extra_warnings = false perform plpgsql_check_pragma('disable:performance_warnings'); return 1; end $$;",
                    &["extra_warnings"]
                ),
                (
                    "perform plpgsql_check_pragma('disable:performance_warnings'); return 1;",
                    &["extra_warnings", "performance_warnings"]
                ),
            ])
        );
    }

    #[test]
    fn other_texts_have_no_scopes() {
        assert_eq!(
            scopes(
                "create function f() returns int language plpgsql as $$
                begin
                  perform pragmatic();
                  raise notice 'pragma: disable:check';
                  -- @plpgsql_check_options: anyelementtype = text
                  return 1;
                end $$;
                select 'pragma:disable:check';
                do $$ begin perform 'pragma:disable:check'; end $$;"
            ),
            owned(&[("perform 'pragma:disable:check';", &["check"])])
        );
    }
}
