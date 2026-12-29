//! The values of a JSONC text with their ranges, so that a migration can edit the text in place
//! and keep its comments and formatting, which a round trip through serde would lose.

use std::ops::Range;

use pgls_line_index::LineIndex;
use pgls_text_edit::RangeEdit;
use pgls_text_size::{TextRange, TextSize};

/// How deeply objects and arrays may nest. A configuration file nests about five levels.
const JSONC_DEPTH_MAX: usize = 64;

/// The objects and arrays are numbered in the order they start.
pub(super) type NodeId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NodeKind {
    Object,
    Array,
    String,
    /// A number, `true`, `false` or `null`.
    Literal,
}

/// A value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Node {
    /// The number of an object or array, which its members name as theirs.
    pub(super) id: NodeId,
    pub(super) range: TextRange,
    pub(super) kind: NodeKind,
}

/// A member of an object.
#[derive(Debug)]
pub(super) struct Member {
    /// The object the member belongs to.
    pub(super) object: NodeId,
    pub(super) key: String,
    pub(super) key_range: TextRange,
    pub(super) value: Node,
    /// The comma after the member, if it has one.
    pub(super) comma: Option<TextSize>,
}

/// What comes next in an open object or array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    KeyOrEnd,
    Colon,
    Value,
    ValueOrEnd,
    CommaOrEnd,
}

/// An object or array whose end hasn't been reached yet.
struct Open {
    id: NodeId,
    start: usize,
    kind: NodeKind,
    expect: Expect,
    key: Option<(String, TextRange)>,
    /// The index of its last member in [`Jsonc::members`].
    last_member: Option<usize>,
}

/// A JSONC text: JSON with `//` and `/* */` comments and trailing commas, like a configuration
/// file. The members of its objects are stored flat, in the order they end.
pub(super) struct Jsonc<'a> {
    text: &'a str,
    line_index: LineIndex,
    members: Vec<Member>,
    root: Option<Node>,
}

impl<'a> Jsonc<'a> {
    /// Parses `text`. Fails at the first character that isn't JSONC, naming its position.
    ///
    /// Cost: one pass over the text, without recursion.
    pub(super) fn parse(text: &'a str) -> Result<Self, String> {
        if u32::try_from(text.len()).is_err() {
            return Err("The file is too large.".to_string());
        }
        let mut jsonc = Self {
            text,
            line_index: LineIndex::new(text),
            members: Vec::new(),
            root: None,
        };
        let bytes = text.as_bytes();
        let mut open: Vec<Open> = Vec::new();
        let mut containers = 0;
        let mut position = 0;
        loop {
            position = jsonc.skip_trivia(position)?;
            let Some(&byte) = bytes.get(position) else {
                break;
            };
            let (expect, top_kind) = match open.last() {
                Some(top) => (top.expect, Some(top.kind)),
                None if jsonc.root.is_none() => (Expect::Value, None),
                None => return Err(jsonc.unexpected(position)),
            };
            match (expect, byte) {
                (Expect::KeyOrEnd | Expect::CommaOrEnd, b'}')
                    if top_kind == Some(NodeKind::Object) =>
                {
                    position = jsonc.close(&mut open, position);
                }
                (Expect::ValueOrEnd | Expect::CommaOrEnd, b']')
                    if top_kind == Some(NodeKind::Array) =>
                {
                    position = jsonc.close(&mut open, position);
                }
                (Expect::CommaOrEnd, b',') => {
                    if let Some(top) = open.last_mut() {
                        if let Some(member) = top
                            .last_member
                            .and_then(|index| jsonc.members.get_mut(index))
                        {
                            member.comma = Some(Self::size(position));
                        }
                        top.expect = if top.kind == NodeKind::Object {
                            Expect::KeyOrEnd
                        } else {
                            Expect::ValueOrEnd
                        };
                    }
                    position += 1;
                }
                (Expect::KeyOrEnd, b'"') => {
                    let end = jsonc.string_end(position)?;
                    let key = serde_json::from_str::<String>(jsonc.slice(position..end))
                        .map_err(|_| jsonc.unexpected(position))?;
                    if let Some(top) = open.last_mut() {
                        top.key = Some((key, Self::range(position, end)));
                        top.expect = Expect::Colon;
                    }
                    position = end;
                }
                (Expect::Colon, b':') => {
                    if let Some(top) = open.last_mut() {
                        top.expect = Expect::Value;
                    }
                    position += 1;
                }
                (Expect::Value | Expect::ValueOrEnd, b'{' | b'[') => {
                    if open.len() >= JSONC_DEPTH_MAX {
                        return Err(format!(
                            "{} nests deeper than {JSONC_DEPTH_MAX} levels.",
                            jsonc.describe(position)
                        ));
                    }
                    let kind = if byte == b'{' {
                        NodeKind::Object
                    } else {
                        NodeKind::Array
                    };
                    containers += 1;
                    open.push(Open {
                        id: containers,
                        start: position,
                        kind,
                        expect: if kind == NodeKind::Object {
                            Expect::KeyOrEnd
                        } else {
                            Expect::ValueOrEnd
                        },
                        key: None,
                        last_member: None,
                    });
                    position += 1;
                }
                (Expect::Value | Expect::ValueOrEnd, b'"') => {
                    let end = jsonc.string_end(position)?;
                    let node = Node {
                        id: 0,
                        range: Self::range(position, end),
                        kind: NodeKind::String,
                    };
                    jsonc.finish_value(&mut open, node);
                    position = end;
                }
                (Expect::Value | Expect::ValueOrEnd, _) => {
                    let rest = jsonc.slice(position..text.len());
                    let end = rest
                        .find(|c: char| c.is_whitespace() || ",:]}/\"{[".contains(c))
                        .map_or(text.len(), |length| position + length);
                    if end == position {
                        return Err(jsonc.unexpected(position));
                    }
                    let node = Node {
                        id: 0,
                        range: Self::range(position, end),
                        kind: NodeKind::Literal,
                    };
                    jsonc.finish_value(&mut open, node);
                    position = end;
                }
                _ => return Err(jsonc.unexpected(position)),
            }
        }
        if !open.is_empty() || jsonc.root.is_none() {
            return Err("The file ends before its JSON value does.".to_string());
        }
        Ok(jsonc)
    }

    pub(super) fn text(&self) -> &'a str {
        self.text
    }

    /// The member of `object` named `key`.
    pub(super) fn member(&self, object: Node, key: &str) -> Option<&Member> {
        self.members_of(object).find(|member| member.key == key)
    }

    /// The members of `object`, in order.
    ///
    /// Cost: O(members of the file), which is a few hundred for a configuration file.
    pub(super) fn members_of(&self, object: Node) -> impl Iterator<Item = &Member> + '_ {
        self.members
            .iter()
            .filter(move |member| object.kind == NodeKind::Object && member.object == object.id)
    }

    /// The object at `path` from the root, the root itself for an empty path.
    pub(super) fn object_at(&self, path: &[&str]) -> Option<Node> {
        let mut object = self.root.filter(|root| root.kind == NodeKind::Object)?;
        for key in path {
            object = self.member(object, key)?.value;
            if object.kind != NodeKind::Object {
                return None;
            }
        }
        Some(object)
    }

    /// The member at `path` from the root.
    pub(super) fn member_at(&self, path: &[&str]) -> Option<&Member> {
        let (key, parents) = path.split_last()?;
        self.member(self.object_at(parents)?, key)
    }

    /// The member whose value is the object or array `node`.
    pub(super) fn owner(&self, node: NodeId) -> Option<&Member> {
        self.members
            .iter()
            .find(|member| member.value.id == node && member.value.id != 0)
    }

    /// The text of a value as written.
    pub(super) fn value_text(&self, node: Node) -> &'a str {
        self.slice(node.range.into())
    }

    /// The value of a string.
    pub(super) fn string(&self, node: Node) -> Option<String> {
        (node.kind == NodeKind::String)
            .then(|| serde_json::from_str(self.value_text(node)).ok())
            .flatten()
    }

    /// From the key of a member to the end of its value.
    pub(super) fn member_range(member: &Member) -> TextRange {
        TextRange::new(member.key_range.start(), member.value.range.end())
    }

    /// The whitespace before `offset` on its line, if there is nothing else.
    pub(super) fn indent(&self, offset: TextSize) -> Option<&'a str> {
        let before = self.slice(self.line_start(offset)..usize::from(offset));
        before.chars().all(char::is_whitespace).then_some(before)
    }

    /// The text from `offset` to the end of its line.
    pub(super) fn rest_of_line(&self, offset: TextSize) -> &'a str {
        let offset = usize::from(offset);
        self.slice(offset..self.next_line_start(offset))
    }

    /// The edit that renames `member` to `key`.
    pub(super) fn rename(member: &Member, key: &str) -> RangeEdit {
        RangeEdit::new(member.key_range, Self::quote(key))
    }

    /// The edits that delete `member` with its comma, and its line if nothing else is on it.
    /// Deleting the only member of an object leaves it empty.
    pub(super) fn delete(&self, member: &Member) -> Vec<RangeEdit> {
        let range = Self::member_range(member);
        let starts_line = self.indent(range.start()).is_some();
        if let Some(comma) = member.comma {
            let start = if starts_line {
                Self::size(self.line_start(range.start()))
            } else {
                range.start()
            };
            let after_comma = usize::from(comma) + 1;
            let rest = self.slice(after_comma..self.next_line_start(after_comma));
            let end = if !starts_line {
                // The spaces up to the next member.
                after_comma + rest.len() - rest.trim_start_matches([' ', '\t']).len()
            } else if rest.trim().is_empty() {
                after_comma + rest.len()
            } else {
                after_comma
            };
            return vec![RangeEdit::new(TextRange::new(start, Self::size(end)), "")];
        }
        let previous = self
            .members
            .iter()
            .take_while(|other| !std::ptr::eq(*other, member))
            .filter(|other| other.object == member.object)
            .last();
        match previous.and_then(|previous| previous.comma) {
            Some(comma) if starts_line => {
                // The line break before the member, so that its line goes.
                let line_start = self.line_start(range.start());
                let mut start = line_start.saturating_sub(1);
                if self.slice(0..start).ends_with('\r') {
                    start -= 1;
                }
                let start = Self::size(start.max(usize::from(comma) + 1));
                vec![
                    RangeEdit::new(TextRange::at(comma, 1.into()), ""),
                    RangeEdit::new(TextRange::new(start, range.end()), ""),
                ]
            }
            Some(comma) => vec![RangeEdit::new(TextRange::new(comma, range.end()), "")],
            None => match self
                .owner(member.object)
                .map(|owner| owner.value.range)
                .or_else(|| {
                    self.root
                        .filter(|root| root.id == member.object)
                        .map(|root| root.range)
                }) {
                Some(object) => vec![RangeEdit::new(
                    TextRange::new(
                        object.start() + TextSize::from(1),
                        object.end() - TextSize::from(1),
                    ),
                    "",
                )],
                None => Vec::new(),
            },
        }
    }

    /// The edits that delete `member`, or the member whose object it is if it is the only one
    /// there, like `typecheck` in `"typecheck": { "searchPath": [] }`.
    pub(super) fn delete_with_emptied_object(&self, member: &Member) -> Vec<RangeEdit> {
        let is_only = self
            .members
            .iter()
            .filter(|other| other.object == member.object)
            .count()
            == 1;
        match self.owner(member.object) {
            Some(owner) if is_only => self.delete(owner),
            _ => self.delete(member),
        }
    }

    /// The edits that add a member to the end of `object`. `member` is its text, which may span
    /// lines indented with `indent`; they are indented like the other members of the object.
    pub(super) fn insert(&self, object: Node, member: &str, indent: &str) -> Vec<RangeEdit> {
        let Some(last) = self.members_of(object).last() else {
            let open = object.range.start() + TextSize::from(1);
            return vec![RangeEdit::new(
                TextRange::empty(open),
                format!(" {member} "),
            )];
        };
        let Some(last_indent) = self.indent(last.key_range.start()) else {
            // Members on one line.
            return match last.comma {
                Some(comma) => vec![RangeEdit::new(
                    TextRange::empty(comma + TextSize::from(1)),
                    format!(" {member},"),
                )],
                None => vec![RangeEdit::new(
                    TextRange::empty(last.value.range.end()),
                    format!(", {member}"),
                )],
            };
        };
        let member = Self::reindent(member, indent, last_indent);
        let value_end = usize::from(last.value.range.end());
        let (after, suffix) = match last.comma {
            Some(comma) => (usize::from(comma) + 1, ","),
            None => (value_end, ""),
        };
        // After a comment at the end of the last member's line, if there is one.
        let line_end = self.next_line_start(after);
        let rest = self.slice(after..line_end).trim();
        let position = if rest.is_empty() || rest.starts_with("//") {
            self.slice(0..line_end).trim_end_matches(['\n', '\r']).len()
        } else {
            after
        };
        let mut edits = Vec::new();
        if suffix.is_empty() {
            edits.push(RangeEdit::new(TextRange::empty(Self::size(value_end)), ","));
        }
        edits.push(RangeEdit::new(
            TextRange::empty(Self::size(position)),
            format!("\n{last_indent}{member}{suffix}"),
        ));
        edits
    }

    /// `text`, which starts at `start` of the text the ranges are relative to, with `edits`
    /// applied. The deletions that overlap, like those of two neighbouring members, are merged.
    /// `None` if other edits overlap.
    pub(super) fn apply_edits(
        text: &str,
        start: TextSize,
        mut edits: Vec<RangeEdit>,
    ) -> Option<String> {
        edits.sort_by_key(|edit| (edit.range.start(), edit.range.end()));
        let mut merged: Vec<RangeEdit> = Vec::with_capacity(edits.len());
        for edit in edits {
            match merged.last_mut() {
                Some(last)
                    if edit.range.start() < last.range.end()
                        && last.new_text.is_empty()
                        && edit.new_text.is_empty() =>
                {
                    last.range = last.range.cover(edit.range);
                }
                _ => merged.push(edit),
            }
        }
        RangeEdit::apply_all(text, start, &merged)
    }

    /// `text` with its lines after the first indented with `to` instead of `from`.
    pub(super) fn reindent(text: &str, from: &str, to: &str) -> String {
        let mut lines = text.split('\n');
        let mut result = lines.next().unwrap_or_default().to_string();
        for line in lines {
            result.push('\n');
            match line.strip_prefix(from) {
                Some(rest) if !line.trim().is_empty() => {
                    result.push_str(to);
                    result.push_str(rest);
                }
                _ => result.push_str(line),
            }
        }
        result
    }

    /// `value` as a JSON string.
    pub(super) fn quote(value: &str) -> String {
        serde_json::Value::from(value).to_string()
    }

    /// The text in `range`, empty if it isn't one of the text.
    fn slice(&self, range: Range<usize>) -> &'a str {
        self.text.get(range).unwrap_or_default()
    }

    fn line_start(&self, offset: TextSize) -> usize {
        self.line_index
            .line_col(offset)
            .and_then(|line_col| self.line_index.line_starts().get(line_col.line as usize))
            .map_or(0, |&start| usize::from(start))
    }

    /// The start of the line after the one of `offset`, or the end of the text.
    fn next_line_start(&self, offset: usize) -> usize {
        self.line_index
            .line_col(Self::size(offset))
            .and_then(|line_col| {
                self.line_index
                    .line_starts()
                    .get(line_col.line as usize + 1)
            })
            .map_or(self.text.len(), |&start| usize::from(start))
    }

    /// The offset after whitespace and comments from `position`.
    fn skip_trivia(&self, mut position: usize) -> Result<usize, String> {
        loop {
            let rest = self.slice(position..self.text.len());
            let trimmed = rest.trim_start();
            position += rest.len() - trimmed.len();
            if trimmed.starts_with("//") {
                position = self.next_line_start(position);
            } else if let Some(comment) = trimmed.strip_prefix("/*") {
                let Some(length) = comment.find("*/") else {
                    return Err(format!(
                        "{} starts a comment that doesn't end.",
                        self.describe(position)
                    ));
                };
                position += length + 4;
            } else {
                return Ok(position);
            }
        }
    }

    /// The end of the string that starts at `start`.
    fn string_end(&self, start: usize) -> Result<usize, String> {
        let bytes = self.text.as_bytes();
        let mut position = start + 1;
        while let Some(&byte) = bytes.get(position) {
            match byte {
                b'\\' => position += 2,
                b'"' => return Ok(position + 1),
                _ => position += 1,
            }
        }
        Err(format!(
            "{} starts a string that doesn't end.",
            self.describe(start)
        ))
    }

    /// Ends the object or array at the top of `open` with the bracket at `position`.
    fn close(&mut self, open: &mut Vec<Open>, position: usize) -> usize {
        if let Some(top) = open.pop() {
            let node = Node {
                id: top.id,
                range: Self::range(top.start, position + 1),
                kind: top.kind,
            };
            self.finish_value(open, node);
        }
        position + 1
    }

    fn finish_value(&mut self, open: &mut [Open], node: Node) {
        let Some(top) = open.last_mut() else {
            self.root = Some(node);
            return;
        };
        if let Some((key, key_range)) = top.key.take() {
            self.members.push(Member {
                object: top.id,
                key,
                key_range,
                value: node,
                comma: None,
            });
            top.last_member = Some(self.members.len() - 1);
        }
        top.expect = Expect::CommaOrEnd;
    }

    fn unexpected(&self, position: usize) -> String {
        format!("{} is not expected there.", self.describe(position))
    }

    /// "The character at line 3, column 5", one-based.
    fn describe(&self, position: usize) -> String {
        match self.line_index.line_col(Self::size(position)) {
            Some(line_col) => format!(
                "The character at line {}, column {}",
                line_col.line + 1,
                line_col.col + 1
            ),
            None => "A character".to_string(),
        }
    }

    /// The text is at most `u32::MAX` long, see [`Self::parse`].
    fn size(offset: usize) -> TextSize {
        TextSize::from(u32::try_from(offset).unwrap_or(u32::MAX))
    }

    fn range(start: usize, end: usize) -> TextRange {
        TextRange::new(Self::size(start), Self::size(end))
    }
}
