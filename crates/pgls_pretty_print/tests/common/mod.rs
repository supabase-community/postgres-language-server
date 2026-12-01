#![allow(
    dead_code,
    reason = "every test crate includes this module and uses only some of it"
)]

use pgls_query::protobuf::Token;

/// Checks the whitespace the formatter wrote between tokens: no space before a comma or `)`, none
/// after `(`, no double space between two tokens on a line, no trailing whitespace and no blank
/// line. Whitespace inside string literals, quoted identifiers and comments is left alone, and so
/// is the space that separates a comment from a parenthesis or comma.
pub(crate) fn whitespace_problems(output: &str) -> Vec<String> {
    let Ok(scan) = pgls_query::scan(output) else {
        // The callers check that the output parses.
        return Vec::new();
    };
    let tokens: Vec<_> = scan
        .tokens
        .iter()
        .filter_map(|token| {
            let range = token.range()?;
            Some((
                Token::try_from(token.token).ok(),
                usize::from(range.start()),
                usize::from(range.end()),
            ))
        })
        .collect();
    let line_at = |offset: usize| {
        let number = output[..offset].matches('\n').count() + 1;
        let start = output[..offset].rfind('\n').map_or(0, |i| i + 1);
        let end = output[offset..]
            .find('\n')
            .map_or(output.len(), |i| offset + i);
        format!("line {number} `{}`", &output[start..end])
    };
    let is_comment =
        |token: Option<Token>| matches!(token, Some(Token::SqlComment | Token::CComment));
    let mut problems = Vec::new();

    for pair in tokens.windows(2) {
        let [(left, _, left_end), (right, right_start, _)] = pair else {
            unreachable!()
        };
        let gap = &output[*left_end..*right_start];
        if gap.is_empty() || gap.contains('\n') {
            continue;
        }
        let problem = if gap.len() > 1 {
            "double space"
        } else if is_comment(*left) || is_comment(*right) {
            continue;
        } else if matches!(left, Some(Token::Ascii40)) {
            "space after `(`"
        } else if matches!(right, Some(Token::Ascii41)) {
            "space before `)`"
        } else if matches!(right, Some(Token::Ascii44)) {
            "space before `,`"
        } else {
            continue;
        };
        problems.push(format!("{problem} in {}", line_at(*left_end)));
    }

    // Whitespace at the end of a line, or a whole line of it, unless it is inside a token such as
    // a multi-line string.
    let inside_token = |offset: usize| {
        tokens
            .iter()
            .any(|(_, start, end)| *start <= offset && offset < *end)
    };
    let lines: Vec<_> = output.split('\n').collect();
    let mut line_start = 0;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_end_matches([' ', '\t']);
        if trimmed.len() < line.len() && !inside_token(line_start + trimmed.len()) {
            problems.push(format!(
                "trailing whitespace in line {} `{line}`",
                index + 1
            ));
        } else if line.is_empty()
            && index > 0
            && index + 1 < lines.len()
            && !inside_token(line_start - 1)
        {
            problems.push(format!("blank line at line {}", index + 1));
        }
        line_start += line.len() + 1;
    }

    problems
}

/// Empty statements in the output: a `;` that follows another `;`, as in `select 1;;`, also with
/// comments between them. Postgres accepts them, so the AST comparison doesn't notice, but they
/// mean a statement wrote a terminator that its parent writes too.
pub(crate) fn empty_statements(output: &str) -> Vec<String> {
    let Ok(scan) = pgls_query::scan(output) else {
        // The callers check that the output parses.
        return Vec::new();
    };
    let tokens: Vec<_> = scan
        .tokens
        .into_iter()
        .filter(|token| {
            !matches!(
                Token::try_from(token.token),
                Ok(Token::SqlComment | Token::CComment)
            )
        })
        .collect();
    tokens
        .windows(2)
        .filter(|pair| {
            pair.iter()
                .all(|token| Token::try_from(token.token) == Ok(Token::Ascii59))
        })
        .map(|pair| format!("empty statement at offset {}", pair[1].start))
        .collect()
}

pub(crate) fn assert_no_empty_statements(output: &str) {
    let problems = empty_statements(output);
    assert!(problems.is_empty(), "{}\n\n{output}", problems.join("\n"));
}

pub(crate) fn assert_clean_whitespace(output: &str) {
    let problems = whitespace_problems(output);
    assert!(
        problems.is_empty(),
        "stray whitespace in the output:\n{}\n\n{output}",
        problems.join("\n")
    );
}

/// Lines indented with the other character than `indent_style` asks for: a tab when indenting with
/// spaces, a space before a tab when indenting with tabs. Alignment after the tabs is written as
/// spaces, so spaces after tabs are fine. Lines inside a multi-line token, such as a function body,
/// keep the indentation of the source.
pub(crate) fn mixed_indentation(output: &str, indent_with_tabs: bool) -> Vec<String> {
    let token_ranges = pgls_query::scan(output)
        .map(|scan| {
            scan.tokens
                .iter()
                .filter_map(|token| token.range().map(std::ops::Range::<usize>::from))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let wrong = if indent_with_tabs { " \t" } else { "\t" };

    let mut problems = Vec::new();
    let mut line_start = 0;
    for (index, line) in output.split('\n').enumerate() {
        let indent = &line[..line.len() - line.trim_start().len()];
        let inside_token = token_ranges
            .iter()
            .any(|range| range.start < line_start && line_start < range.end);
        if indent.contains(wrong) && !inside_token {
            problems.push(format!("mixed indentation in line {} `{line}`", index + 1));
        }
        line_start += line.len() + 1;
    }
    problems
}

/// Columns a line may need besides its indentation and its longest token before the formatter is
/// expected to break it: a keyword or punctuation around an unbreakable token, `passing '...'` or
/// `as "..."` for instance.
const WIDTH_OVERHEAD: usize = 12;

/// Lines longer than `max_line_length`, counting a tab as `tab_width` columns.
///
/// A line is excused when its indentation and its longest token leave no room to break it: a long
/// string literal, quoted identifier or function body, or code nested so deeply that little room is
/// left. String literals count like any other token, so a call that merely has a literal among its
/// arguments still has to break. A `--` comment ending the line is written as in the source and is
/// not counted.
pub(crate) fn width_problems(
    output: &str,
    max_line_length: usize,
    tab_width: usize,
) -> Vec<String> {
    let tokens: Vec<_> = pgls_query::scan(output)
        .map(|scan| {
            scan.tokens
                .iter()
                .filter_map(|token| {
                    Some((
                        std::ops::Range::<usize>::from(token.range()?),
                        Token::try_from(token.token) == Ok(Token::SqlComment),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let columns = |text: &str| -> usize {
        text.chars()
            .map(|c| if c == '\t' { tab_width } else { 1 })
            .sum()
    };

    let mut problems = Vec::new();
    let mut line_start = 0;
    for (index, line) in output.split('\n').enumerate() {
        let line_end = line_start + line.len();
        let code_end = tokens
            .iter()
            .find(|(range, line_comment)| {
                *line_comment && range.start >= line_start && range.start < line_end
            })
            .map_or(line_end, |(range, _)| range.start);
        let code = output[line_start..code_end].trim_end();
        let width = columns(code);
        if width > max_line_length {
            let indent = columns(&code[..code.len() - code.trim_start().len()]);
            let longest_token = tokens
                .iter()
                .map(|(range, _)| {
                    let start = range.start.max(line_start);
                    let end = range.end.min(code_end);
                    output
                        .get(start..end)
                        .map_or(0, |piece| piece.chars().count())
                })
                .max()
                .unwrap_or(0);
            if indent + longest_token + WIDTH_OVERHEAD <= max_line_length {
                problems.push(format!(
                    "line {} has {width} columns, more than {max_line_length}: `{line}`",
                    index + 1
                ));
            }
        }
        line_start = line_end + 1;
    }
    problems
}

/// The files of Postgres' regression suite of every recorded version the parser knows, with their
/// major version. Newer versions may have syntax the parser doesn't know yet.
pub(crate) fn regress_files() -> Vec<(u32, pgls_postgres_regress::File)> {
    let parser_major = pgls_query::parse("select 1")
        .expect("parse select 1")
        .protobuf
        .version as u32
        / 10000;
    pgls_postgres_regress::versions()
        .into_iter()
        .filter(|version| version.major <= parser_major)
        .flat_map(|version| {
            let major = version.major;
            version.files().into_iter().map(move |file| (major, file))
        })
        .collect()
}
