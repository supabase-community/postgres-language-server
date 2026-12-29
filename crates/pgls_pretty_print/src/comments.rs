use std::collections::{HashMap, HashSet};

use pgls_query::{NodeEnum, NodeRef, Whitespace, protobuf::BoolExprType, protobuf::Token};

use crate::codegen::node_location::node_location;
use crate::source::Source;

/// A comment found in the source of a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Comment {
    pub text: String,
    /// True for `--` comments, which run to the end of the line and therefore force a break.
    pub line_comment: bool,
    /// True when the source comment was preceded only by whitespace on its line.
    ///
    /// This matters when no AST node follows the comment, for example commented-out columns just
    /// before a closing parenthesis. They fall back to the previous node for attachment, but must
    /// still start on their own line rather than being appended to that node.
    pub own_line: bool,
    /// True for a line comment written after a list comma, `a, -- note`. It stays after the comma
    /// rather than moving onto the next item's line.
    pub after_separator: bool,
    /// The keyword following this comment's consecutive comment group, in lower case, when no
    /// node starts there, such as `else` in `then 'x' /* why */ else 'y'`. A comma counts too,
    /// `,`, for a comment within the line of the item before it, as in
    /// `(1, 'a') /* why */, (2, 'b')`. On a line of its own, it documents the next item.
    ///
    /// For clause keywords, the comment is attached to the following node, but the parent emits
    /// the keyword first. A parent that knows the keyword takes such comments before writing it,
    /// so that they don't move past it. Comments before a CASE's END are attached to that CASE
    /// separately, because no branch follows END.
    pub before_keyword: Option<String>,
    /// True for a comment after the last token of the statement, before its terminator, as in
    /// `drop table a -- why`. When no node holds it, it is emitted before the terminator.
    pub ends_statement: bool,
    /// True for a comment right after a `]`, as in `a[1] -- why`. It is attached to the last node
    /// before the brackets, and the subscripted expression prints it after them.
    pub after_brackets: bool,
}

/// Comments of a statement, indexed by the node they surround.
#[derive(Debug, Default)]
pub(crate) struct AttachedComments {
    /// Comments emitted before the node at this location.
    pub leading_by_location: HashMap<i32, Vec<Comment>>,
    /// Comments emitted after the node at this location.
    pub trailing_by_location: HashMap<i32, Vec<Comment>>,
    /// Comments emitted before a CASE's END, indexed by the CASE's source location. A branch's
    /// last node may be inside a function or another CASE, so it cannot hold these comments.
    pub before_case_end_by_location: HashMap<i32, Vec<Comment>>,
    /// Comments after the last token of a statement that has no node with a location, like
    /// `begin -- why`. They are emitted before the terminator.
    pub ending_statement: Vec<Comment>,
    /// Comments that neither neighbour can hold: a line comment written after a statement
    /// terminator, or a comment within a statement that has no node with a location. The caller
    /// must not reformat a statement that has any: emitting it would drop them.
    pub unattached: Vec<Comment>,
    /// The locations comments are attached to, in source order.
    pub node_locations: Vec<i32>,
}

/// Which side of a node a comment ends up on, once the node is known.
#[derive(Clone, Copy)]
enum Placement {
    /// Emitted before the node at this location.
    Leading(i32),
    /// Emitted after the node at this location.
    Trailing(i32),
}

/// Attaches every comment of the statement to a nearby AST node.
///
/// Attachment is positional because libpg_query drops comments from the AST, and positional is
/// enough: nodes carrying an i32 location field preserve the byte offset they were parsed from.
/// A comment preceded only by whitespace on its line is leading and belongs to the next node. A
/// comment following SQL on the same line is trailing and belongs to the previous node.
pub(crate) fn attach_comments(source: &Source<'_>, ast: &NodeEnum) -> AttachedComments {
    let mut attached = AttachedComments::default();

    let comments = collect_comments(source);
    if comments.is_empty() {
        return attached;
    }

    let mut locations = collect_node_locations(ast);
    locations.sort_unstable();
    let case_locations = ast
        .iter()
        .filter_map(|node| match node {
            NodeRef::CaseExpr(case) => Some(case.location),
            _ => None,
        })
        .collect();
    let column_locations: HashSet<i32> = ast
        .iter()
        .filter_map(|node| match node {
            NodeRef::ColumnRef(column) => Some(column.location),
            _ => None,
        })
        .collect();
    let sql = source.sql;
    let keyword_after = keywords_after_comments(source, &locations, &case_locations);
    let end = source.statement_end();
    let bracket_starts = source.bracket_starts();
    let mut group_placements = HashMap::new();

    for mut source_comment in comments {
        // A `\r` ends a line for Postgres too, like the line comment `--}` of `--}\r--`, so
        // the `--` after it starts a line of its own.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L210
        let line_start = sql[..source_comment.start]
            .rfind(['\n', '\r'])
            .map_or(0, |offset| offset + 1);
        let line_prefix = &sql[line_start..source_comment.start];
        // Without Postgres' whitespace before the comment, not Unicode's: a non-ASCII character
        // like `\u{a0}` is a name, which the comment trails.
        let line_code = line_prefix.trim_end_matches(Whitespace::CHARS);
        source_comment.comment.own_line = line_code.is_empty();
        source_comment.comment.ends_statement =
            end.is_some_and(|(last_token_end, terminator_start)| {
                last_token_end <= source_comment.start && source_comment.end <= terminator_start
            });

        // A line comment written after a terminator documents the next statement, not this one.
        // Attaching it here would move it across a statement boundary.
        if source_comment.comment.line_comment && line_code.ends_with(';') {
            attached.unattached.push(source_comment.comment);
            continue;
        }

        // A line comment ending a line after a comma belongs to the item before the comma. The
        // emitter holds it back until that comma is written.
        source_comment.comment.after_separator = source_comment.comment.line_comment
            && !source_comment.comment.own_line
            && line_code.ends_with(',');

        let next = locations
            .iter()
            .find(|location| **location as usize >= source_comment.end)
            .copied();
        let previous = locations
            .iter()
            .rev()
            .find(|location| **location as usize <= source_comment.start)
            .copied();
        let code_end = line_start + line_code.len();
        // Brackets end the node before them, like the array of `array[1, 2]`, the column of `a[1]`
        // or the type of `int[]`. A comment after them belongs to that node, not to one inside the
        // brackets, nor to the next one, which may follow a keyword its parent prints first.
        let brackets_start = source.subscripts_start(code_end, &bracket_starts);
        source_comment.comment.after_brackets = brackets_start.is_some();
        let previous = match brackets_start {
            Some(start) => locations
                .iter()
                .rev()
                .find(|location| **location as usize <= start)
                .copied(),
            None => previous,
        };
        // An empty `array[ -- x` has no node that the comment can lead.
        let opens_empty_brackets = line_code.ends_with('[')
            && !bracket_starts.iter().any(|(end, start)| {
                start + 1 == code_end && next.is_some_and(|location| (location as usize) < *end)
            });

        // A column named like a clause keyword, as `set` in `(set -- x\n::int)`, isn't one.
        let last_word_start = line_code
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
            .map_or(0, |(offset, c)| offset + c.len_utf8());
        let names_a_column = i32::try_from(line_start + last_word_start)
            .is_ok_and(|start| column_locations.contains(&start));

        let leads = !source_comment.comment.after_separator
            && (!source_comment.comment.line_comment
                || line_code.is_empty()
                || (ends_with_clause_header(line_prefix) && !names_a_column)
                || (ends_with_structural_separator(line_prefix) && !opens_empty_brackets));

        let anchor = keyword_after.get(&source_comment.start);
        // A comma only anchors a comment within the line of the item before it.
        let within_line =
            !(source_comment.comment.own_line || source_comment.comment.text.contains('\n'));
        source_comment.comment.before_keyword = anchor
            .map(|anchor| anchor.keyword.clone())
            .filter(|keyword| keyword != "," || within_line);
        if let Some(case_location) = anchor.and_then(|anchor| anchor.case_location) {
            attached
                .before_case_end_by_location
                .entry(case_location)
                .or_default()
                .push(source_comment.comment);
            continue;
        }

        // The preferred side first, the other one as a fallback. A comment closing a list or a
        // statement has no node after it, and printing it after the node it already follows in the
        // source keeps it where its author wrote it, where refusing the statement keeps nothing.
        let placement = if leads {
            next.map(Placement::Leading)
                .or_else(|| previous.map(Placement::Trailing))
        } else {
            previous
                .map(Placement::Trailing)
                .or_else(|| next.map(Placement::Leading))
        };
        // A block comment followed by a line comment must not land on opposite sides of a node.
        // Keep the entire group on the side chosen for its first comment, in source order.
        let placement = match anchor {
            Some(anchor) => *group_placements
                .entry(anchor.group_start)
                .or_insert(placement),
            None => placement,
        };

        match placement {
            Some(Placement::Leading(location)) => attached
                .leading_by_location
                .entry(location)
                .or_default()
                .push(source_comment.comment),
            Some(Placement::Trailing(location)) => attached
                .trailing_by_location
                .entry(location)
                .or_default()
                .push(source_comment.comment),
            None if source_comment.comment.ends_statement => {
                attached.ending_statement.push(source_comment.comment)
            }
            None => attached.unattached.push(source_comment.comment),
        }
    }

    attached.node_locations = locations;
    attached
}

/// Returns whether `line_prefix` ends with a SQL clause or connective keyword.
///
/// Such a keyword is not represented by an AST node with its own source location. A line comment
/// immediately after it must therefore be emitted before the following expression, not after the
/// previously emitted AST node.
fn ends_with_clause_header(line_prefix: &str) -> bool {
    const HEADERS: &[&str] = &[
        "SELECT",
        "FROM",
        "WHERE",
        "GROUP BY",
        "HAVING",
        "WINDOW",
        "ORDER BY",
        "LIMIT",
        "OFFSET",
        "FETCH",
        "JOIN",
        "ON",
        "USING",
        "AND",
        "OR",
        "CASE",
        "WHEN",
        "THEN",
        "ELSE",
        "VALUES",
        "SET",
        "RETURNING",
        "UNION",
        "INTERSECT",
        "EXCEPT",
    ];

    let normalized = line_prefix
        .trim_end_matches(Whitespace::CHARS)
        .to_ascii_uppercase();

    HEADERS.iter().any(|header| {
        let Some(prefix) = normalized.strip_suffix(header) else {
            return false;
        };

        prefix.is_empty()
            || prefix
                .chars()
                .last()
                .is_some_and(|c| Whitespace::CHARS.contains(&c))
    })
}

/// Returns whether `line_prefix` ends with punctuation that separates AST nodes.
///
/// Commas, opening parentheses and opening brackets are emitted by parent formatters rather than a
/// dedicated AST node.
/// A comment after one of them must be emitted before the following node; otherwise it is
/// incorrectly attached to the last child inside the preceding expression on the next pass.
/// A closing parenthesis or bracket can finish a semantic expression, so a following comment belongs
/// to that expression rather than to the next node.
fn ends_with_structural_separator(line_prefix: &str) -> bool {
    matches!(
        line_prefix
            .trim_end_matches(Whitespace::CHARS)
            .chars()
            .last(),
        Some(',' | '(' | '[')
    )
}

struct SourceComment {
    start: usize,
    end: usize,
    comment: Comment,
}

struct KeywordAnchor {
    keyword: String,
    group_start: usize,
    /// The CASE closed by END, if this is a comment before a CASE's END.
    case_location: Option<i32>,
}

/// Anchors every comment in a consecutive group to the following keyword, when no node starts
/// there. A comma counts as such a keyword, but anchors only the comment right before it. Matching
/// CASE and END tokens identifies the expression that owns a closing comment.
fn keywords_after_comments(
    source: &Source<'_>,
    locations: &[i32],
    case_locations: &HashSet<i32>,
) -> HashMap<usize, KeywordAnchor> {
    use pgls_query::protobuf::KeywordKind;

    let mut keywords = HashMap::new();
    let mut pending_comments = Vec::new();
    let mut cases = Vec::new();
    let mut parentheses = 0usize;
    let mut previous_token = None;
    for token in &source.tokens {
        let kind = Token::try_from(token.token).ok();
        let case_location = match kind {
            Some(Token::SqlComment | Token::CComment) => {
                pending_comments.extend(token.range().map(|range| usize::from(range.start())));
                continue;
            }
            Some(Token::Ascii40) => {
                parentheses += 1;
                None
            }
            Some(Token::Ascii41) => {
                parentheses = parentheses.saturating_sub(1);
                None
            }
            Some(Token::Case) if case_locations.contains(&token.start) => {
                cases.push((token.start, parentheses));
                None
            }
            // END can also name a field, `t.end`, or a subquery column, `select 2 end`. Neither
            // closes the surrounding CASE. Likewise, a column alias called CASE must not open one.
            Some(Token::EndP)
                if previous_token != Some(Token::Ascii46)
                    && cases.last().is_some_and(|(_, depth)| *depth == parentheses) =>
            {
                cases.pop().map(|(location, _)| location)
            }
            _ => None,
        };
        previous_token = kind;
        let is_comma = kind == Some(Token::Ascii44);
        if !pending_comments.is_empty()
            && (token.keyword_kind != KeywordKind::NoKeyword as i32 || is_comma)
            && locations.binary_search(&token.start).is_err()
            && let Some(keyword) = token.text(source.sql)
        {
            // A comma anchors only the comment right before it, in a group of its own: the
            // comments before it may belong to different items, and placing them together moves
            // them on every pass.
            let anchored = if is_comma {
                pending_comments
                    .last()
                    .map(std::slice::from_ref)
                    .unwrap_or_default()
            } else {
                &pending_comments[..]
            };
            let group_start = anchored.first().copied().unwrap_or_default();
            for &comment_start in anchored {
                keywords.insert(
                    comment_start,
                    KeywordAnchor {
                        keyword: keyword.to_ascii_lowercase(),
                        group_start,
                        case_location,
                    },
                );
            }
        }
        pending_comments.clear();
    }
    keywords
}

/// Every comment of the statement, with its source range, in source order.
fn collect_comments(source: &Source<'_>) -> Vec<SourceComment> {
    source
        .tokens
        .iter()
        .filter_map(|token| {
            let kind = Token::try_from(token.token).ok()?;
            let line_comment = match kind {
                Token::SqlComment => true,
                Token::CComment => false,
                _ => return None,
            };

            let range = token.range()?;
            let (start, end) = (usize::from(range.start()), usize::from(range.end()));
            let text = token
                .text(source.sql)?
                .trim_end_matches(Whitespace::CHARS)
                .to_string();

            Some(SourceComment {
                start,
                end,
                comment: Comment {
                    text,
                    line_comment,
                    own_line: false,
                    after_separator: false,
                    before_keyword: None,
                    ends_statement: false,
                    after_brackets: false,
                },
            })
        })
        .collect()
}

fn collect_node_locations(ast: &NodeEnum) -> Vec<i32> {
    ast.iter()
        // AND/OR locations point between their operands, but the BoolExpr is emitted before
        // either operand. Attach comments there to the following operand instead.
        .filter(|node| {
            !matches!(node, NodeRef::BoolExpr(expr) if expr.boolop() != BoolExprType::NotExpr)
        })
        .filter_map(|node| node_location(&node))
        .filter(|location| *location >= 0)
        .collect()
}

pub(crate) fn first_node_location(ast: NodeRef<'_>) -> Option<i32> {
    ast.iter()
        .filter_map(|node| node_location(&node))
        .filter(|location| *location >= 0)
        .min()
}

/// The location of the node of `ast` that starts last in the source. A trailing comment written
/// after `ast` is attached there.
pub(crate) fn last_node_location(ast: NodeRef<'_>) -> Option<i32> {
    ast.iter()
        .filter_map(|node| node_location(&node))
        .filter(|location| *location >= 0)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(sql: &str) -> pgls_query::NodeEnum {
        pgls_query::parse(sql)
            .expect("parse")
            .into_root()
            .expect("root")
    }

    #[test]
    fn a_comment_attaches_to_the_node_that_follows_it() {
        let sql = "SELECT\n-- pick the magic value\n1 FROM s.t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert_eq!(attached.leading_by_location.len(), 1);
        assert!(attached.trailing_by_location.is_empty());

        let comments = attached
            .leading_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, "-- pick the magic value");
        assert!(comments[0].line_comment);
    }

    #[test]
    fn a_block_comment_is_not_a_line_comment() {
        let sql = "SELECT /* inline */ 1 FROM s.t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        let comments = attached
            .leading_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].text, "/* inline */");
        assert!(!comments[0].line_comment);
    }

    #[test]
    fn a_trailing_comment_attaches_to_the_node_that_precedes_it() {
        let sql = "SELECT * FROM t WHERE a = 1 -- context\nAND b = 2";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert!(attached.leading_by_location.is_empty());
        assert_eq!(attached.trailing_by_location.len(), 1);

        let comments = attached
            .trailing_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].text, "-- context");
        assert!(comments[0].line_comment);
    }

    #[test]
    fn a_comment_after_a_clause_header_attaches_to_the_node_that_follows_it() {
        let sql = "SELECT * FROM t ORDER BY -- sort by name\nname";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert_eq!(attached.leading_by_location.len(), 1);
        assert!(attached.trailing_by_location.is_empty());

        let comments = attached
            .leading_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].text, "-- sort by name");
        assert!(comments[0].line_comment);
    }

    #[test]
    fn a_line_comment_after_a_comma_stays_with_the_item_before_it() {
        let sql = "SELECT a, -- the first column\nb FROM t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert!(attached.leading_by_location.is_empty());
        assert_eq!(attached.trailing_by_location.len(), 1);

        let comments = attached
            .trailing_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].text, "-- the first column");
        assert!(comments[0].after_separator);
    }

    #[test]
    fn a_comment_after_an_opening_parenthesis_attaches_to_the_node_that_follows_it() {
        let sql = "SELECT f( -- the argument\na) FROM t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert_eq!(attached.leading_by_location.len(), 1);
        assert!(attached.trailing_by_location.is_empty());
    }

    #[test]
    fn a_comment_with_no_node_after_it_falls_back_to_the_previous_node() {
        let sql = "SELECT 1 FROM s.t -- trailing";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.unattached.is_empty());
        assert_eq!(attached.trailing_by_location.len(), 1);
        let comments = attached
            .trailing_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].text, "-- trailing");
    }

    #[test]
    fn a_comment_after_a_statement_terminator_stays_unattached() {
        let sql = "SELECT 1 FROM s.t; -- trailing";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert_eq!(attached.unattached.len(), 1);
        assert!(!attached.unattached[0].ends_statement);
        assert_eq!(attached.unattached[0].text, "-- trailing");
    }

    #[test]
    fn a_comment_after_the_last_token_ends_the_statement() {
        let sql = "SELECT 1 /* inside */ FROM s.t /* a */ -- b\n;";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        let comments: Vec<_> = attached
            .trailing_by_location
            .values()
            .flatten()
            .map(|comment| (comment.text.as_str(), comment.ends_statement))
            .collect();
        assert_eq!(comments, [("/* a */", true), ("-- b", true)]);
        let leading: Vec<_> = attached.leading_by_location.values().flatten().collect();
        assert!(!leading[0].ends_statement);
    }

    #[test]
    fn a_comment_ending_a_statement_without_a_located_node_waits_for_the_terminator() {
        let sql = "drop -- inside\ntable a -- end\n;";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert_eq!(attached.unattached.len(), 1);
        assert_eq!(attached.unattached[0].text, "-- inside");
        assert_eq!(attached.ending_statement.len(), 1);
        assert_eq!(attached.ending_statement[0].text, "-- end");
    }

    #[test]
    fn a_comment_before_a_keyword_records_the_keyword() {
        let sql = "SELECT CASE WHEN a THEN 'x' /* why */ ELSE 'y' END";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        let comments = attached
            .leading_by_location
            .values()
            .next()
            .expect("one entry");
        assert_eq!(comments[0].before_keyword.as_deref(), Some("else"));
    }

    #[test]
    fn a_comment_before_a_comma_records_the_comma_when_it_is_within_the_line_of_the_item() {
        for (sql, expected) in [
            ("SELECT a /* why */, b", Some(",")),
            ("SELECT a\n/* why */, b", None),
            ("SELECT a /* why\n */, b", None),
        ] {
            let attached = attach_comments(&Source::scan(sql), &parse(sql));

            let comments = attached
                .leading_by_location
                .values()
                .next()
                .expect("one entry");
            assert_eq!(comments[0].before_keyword.as_deref(), expected, "{sql}");
        }
    }

    #[test]
    fn a_comment_before_end_is_anchored_to_its_case() {
        let sql = "SELECT CASE WHEN a THEN 1 ELSE 2 /* last */ END FROM t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.leading_by_location.is_empty());
        assert!(attached.trailing_by_location.is_empty());
        let case_location = sql.find("CASE").unwrap() as i32;
        assert_eq!(
            attached.before_case_end_by_location[&case_location][0].text,
            "/* last */"
        );
    }

    #[test]
    fn a_statement_without_comments_produces_an_empty_map() {
        let sql = "SELECT 1 FROM s.t";
        let attached = attach_comments(&Source::scan(sql), &parse(sql));

        assert!(attached.leading_by_location.is_empty());
        assert!(attached.trailing_by_location.is_empty());
        assert!(attached.before_case_end_by_location.is_empty());
        assert!(attached.ending_statement.is_empty());
        assert!(attached.unattached.is_empty());
    }
}
