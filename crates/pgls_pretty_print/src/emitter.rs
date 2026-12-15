use std::collections::{HashMap, HashSet};

use pgls_query::protobuf::{PLpgSqlDatum, PLpgSqlExpr, PLpgSqlFunction};
use pgls_query_ext::plpgsql_body::{CursorArgument, PlpgsqlBody};
use pgls_statement_splitter::plpgsql::PlpgsqlDeclaration;

pub(crate) use crate::codegen::token_kind::TokenKind;
use crate::{Comment, FormatConfig};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LineType {
    /// Must break (semicolon, etc.)
    Hard,
    /// Break if group doesn't fit
    Soft,
    /// Break if group doesn't fit, but collapse to space if it does
    SoftOrSpace,
    /// Break only when the next item would exceed the configured line width.
    Fill,
    /// Like `Fill`, but disappears instead of becoming a space when the item fits.
    FillNoSpace,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LayoutEvent {
    Token(TokenKind),
    Space,
    Line(LineType),
    /// A comment from the source. `line_comment` is true for `--`, which runs to the end of the
    /// line and therefore forbids collapsing the enclosing group.
    Comment {
        text: String,
        line_comment: bool,
    },
    GroupStart,
    GroupEnd,
    IndentStart,
    IndentEnd,
    /// Align continuation lines with the current column until `AlignEnd`.
    AlignStart,
    AlignEnd,
}

/// Collects layout events for the renderer.
///
/// The emitter holds the configuration because some options decide which tokens exist at all,
/// such as where a comma sits in a list, and not merely how a token is rendered. `'b` is the
/// lifetime of the PL/pgSQL body that is emitted, see [`Self::set_plpgsql_body`].
#[derive(Debug)]
pub(crate) struct EventEmitter<'b> {
    pub events: Vec<LayoutEvent>,
    config: FormatConfig,
    /// Comments still waiting to be emitted before a node, by source location.
    /// Entries are removed as they are emitted so that a comment cannot be printed twice, and so
    /// that the caller can check the map is empty afterwards.
    leading_comments: HashMap<i32, Vec<Comment>>,
    /// Comments still waiting to be emitted after a node, by source location.
    trailing_comments: HashMap<i32, Vec<Comment>>,
    /// Comments waiting for the END of the CASE at this source location.
    comments_before_case_end: HashMap<i32, Vec<Comment>>,
    /// Comments after the last token of a statement without a node with a location, waiting for
    /// the terminator.
    comments_ending_statement: Vec<Comment>,
    /// Line comments written after a list comma, waiting for the emitter to reach that comma.
    comments_after_separator: Vec<Comment>,
    /// `config.layout` as configured, while `with_layout` overrides it for part of a statement.
    configured_layout: crate::Layout,
    /// Identifiers the parser truncated, by their truncated name, as written in the source.
    truncated_identifiers: HashMap<String, String>,
    /// The locations comments are attached to, in source order.
    node_locations: Vec<i32>,
    /// The `INTO` clause of a PL/pgSQL `SELECT`, which the next `SELECT` writes after its select
    /// list, see [`Self::set_select_into`].
    select_into: Option<Vec<LayoutEvent>>,
    /// The body of the PL/pgSQL function that is emitted, with its split and the function that
    /// libpg_query compiled of it.
    plpgsql_body: Option<&'b PlpgsqlBody>,
    /// The declaration of each variable as an index into the declarations of the split, by the
    /// number of the variable, see [`PlpgsqlSplit::declarations_by_dno`].
    ///
    /// [`PlpgsqlSplit::declarations_by_dno`]: pgls_statement_splitter::plpgsql::PlpgsqlSplit::declarations_by_dno
    plpgsql_declarations: Vec<Option<usize>>,
    /// The variables that are arguments of a cursor, which the cursor's declaration declares.
    plpgsql_cursor_arguments: HashSet<i32>,
    /// The arguments that `OPEN` and `FOR` loops over a cursor pass, as written, by the address
    /// of the query that PL/pgSQL builds of them, in ascending order, see
    /// [`PlpgsqlBody::cursor_arguments`].
    plpgsql_written_cursor_arguments: Vec<(usize, Vec<CursorArgument>)>,
}

impl<'b> EventEmitter<'b> {
    /// An emitter without comments, for unit tests that look at the events.
    #[cfg(test)]
    pub(crate) fn new(config: FormatConfig) -> Self {
        Self::with_comments(config, HashMap::new(), HashMap::new())
    }

    pub(crate) fn config(&self) -> &FormatConfig {
        &self.config
    }

    /// The layout from the configuration, which `with_layout` does not change.
    pub(crate) fn configured_layout(&self) -> crate::Layout {
        self.configured_layout.clone()
    }

    /// Emits `body` with `layout` in place of the configured one.
    pub(crate) fn with_layout(&mut self, layout: crate::Layout, body: impl FnOnce(&mut Self)) {
        let previous = std::mem::replace(&mut self.config.layout, layout);
        body(self);
        self.config.layout = previous;
    }

    pub(crate) fn with_comments(
        config: FormatConfig,
        leading_comments: HashMap<i32, Vec<Comment>>,
        trailing_comments: HashMap<i32, Vec<Comment>>,
    ) -> Self {
        Self {
            events: Vec::new(),
            configured_layout: config.layout.clone(),
            config,
            leading_comments,
            trailing_comments,
            comments_before_case_end: HashMap::new(),
            comments_ending_statement: Vec::new(),
            truncated_identifiers: HashMap::new(),
            node_locations: Vec::new(),
            comments_after_separator: Vec::new(),
            select_into: None,
            plpgsql_body: None,
            plpgsql_declarations: Vec::new(),
            plpgsql_cursor_arguments: HashSet::new(),
            plpgsql_written_cursor_arguments: Vec::new(),
        }
    }

    /// The PL/pgSQL body that is emitted, whose function its statements and declarations refer
    /// to, with the declaration of each variable of the function, see
    /// [`PlpgsqlSplit::declarations_by_dno`]. The emitter borrows the body and copies nothing of
    /// it.
    ///
    /// [`PlpgsqlSplit::declarations_by_dno`]: pgls_statement_splitter::plpgsql::PlpgsqlSplit::declarations_by_dno
    pub(crate) fn set_plpgsql_body(
        &mut self,
        body: &'b PlpgsqlBody,
        declarations: Vec<Option<usize>>,
    ) {
        self.plpgsql_cursor_arguments = body
            .function()
            .map(PLpgSqlFunction::cursor_arguments)
            .unwrap_or_default();
        self.plpgsql_written_cursor_arguments = body
            .function()
            .map(|function| body.cursor_arguments(function))
            .unwrap_or_default()
            .into_iter()
            .map(|(query, arguments)| (std::ptr::from_ref(query) as usize, arguments))
            .collect();
        self.plpgsql_written_cursor_arguments
            .sort_unstable_by_key(|(address, _)| *address);
        self.plpgsql_body = Some(body);
        self.plpgsql_declarations = declarations;
    }

    /// The function of the PL/pgSQL body that is emitted, see [`Self::set_plpgsql_body`].
    fn plpgsql_function(&self) -> Option<&'b PLpgSqlFunction> {
        self.plpgsql_body?.function()
    }

    /// The variable `dno` of the PL/pgSQL function.
    pub(crate) fn plpgsql_datum(&self, dno: i32) -> Option<&'b PLpgSqlDatum> {
        self.plpgsql_function()?
            .datums
            .get(usize::try_from(dno).ok()?)
    }

    /// The declaration of the variable `dno` as written.
    pub(crate) fn plpgsql_declaration(&self, dno: i32) -> Option<PlpgsqlDeclaration> {
        let index = (*self.plpgsql_declarations.get(usize::try_from(dno).ok()?)?)?;
        self.plpgsql_body?.split().declarations.get(index).copied()
    }

    /// The PL/pgSQL body that is emitted, whose value the ranges of its split and declarations
    /// are in.
    pub(crate) fn plpgsql_body(&self) -> Option<&'b PlpgsqlBody> {
        self.plpgsql_body
    }

    /// The arguments that an `OPEN` or a `FOR` loop over a cursor of the PL/pgSQL function passes,
    /// as written, of which PL/pgSQL builds `argquery`. `None` where they weren't found. Takes
    /// O(log statements).
    pub(crate) fn plpgsql_written_cursor_arguments(
        &self,
        argquery: &PLpgSqlExpr,
    ) -> Option<Vec<CursorArgument>> {
        let address = std::ptr::from_ref(argquery) as usize;
        let index = self
            .plpgsql_written_cursor_arguments
            .binary_search_by_key(&address, |(address, _)| *address)
            .ok()?;
        Some(self.plpgsql_written_cursor_arguments.get(index)?.1.clone())
    }

    /// Whether the variable `dno` is an argument of a cursor, which isn't declared on its own.
    pub(crate) fn is_plpgsql_cursor_argument(&self, dno: i32) -> bool {
        self.plpgsql_cursor_arguments.contains(&dno)
    }

    /// The variable of the function's output parameters, `-1` without them.
    pub(crate) fn plpgsql_out_param_varno(&self) -> i32 {
        self.plpgsql_function()
            .map_or(-1, |function| function.out_param_varno)
    }

    /// Hands the events of a PL/pgSQL `INTO target` to the `SELECT` emitted next, which writes
    /// them after its select list, where PL/pgSQL code has them. The caller writes them at the end
    /// of its statement if no `SELECT` took them: PL/pgSQL takes `INTO` from anywhere in the
    /// statement.
    pub(crate) fn set_select_into(&mut self, events: Option<Vec<LayoutEvent>>) {
        self.select_into = events;
    }

    /// The events given to [`Self::set_select_into`], if no `SELECT` took them yet.
    pub(crate) fn take_select_into(&mut self) -> Option<Vec<LayoutEvent>> {
        self.select_into.take()
    }

    /// Comments anchored to a CASE's closing keyword rather than to a node inside its last branch.
    pub(crate) fn set_comments_before_case_end(&mut self, comments: HashMap<i32, Vec<Comment>>) {
        self.comments_before_case_end = comments;
    }

    pub(crate) fn take_comments_before_case_end_at(&mut self, location: i32) {
        let comments = self
            .comments_before_case_end
            .remove(&location)
            .unwrap_or_default();
        self.emit_trailing_comments(comments);
    }

    /// Comments after the last token of a statement that has no node with a location.
    pub(crate) fn set_comments_ending_statement(&mut self, comments: Vec<Comment>) {
        self.comments_ending_statement = comments;
    }

    /// Emits and consumes the comments after the last token of the statement that no node took:
    /// those of a statement without a node with a location, and those following its last node when
    /// the printer writes that node without its comments, like the value of `set a = a -- why`.
    /// Call it right after the statement, before its terminator.
    pub(crate) fn take_comments_ending_statement(&mut self) {
        let mut comments = std::mem::take(&mut self.comments_ending_statement);
        if let Some(last) = self.node_locations.last()
            && let Some(trailing) = self.trailing_comments.get_mut(last)
        {
            let (ending, rest): (Vec<_>, Vec<_>) = std::mem::take(trailing)
                .into_iter()
                .partition(|comment| comment.ends_statement);
            if rest.is_empty() {
                self.trailing_comments.remove(last);
            } else {
                *trailing = rest;
            }
            comments.extend(ending);
        }
        self.emit_trailing_comments(comments);
    }

    /// Identifiers of the source that the parser truncated, by their truncated name. The emitter
    /// writes them as written rather than as the AST has them.
    pub(crate) fn set_truncated_identifiers(&mut self, identifiers: HashMap<String, String>) {
        self.truncated_identifiers = identifiers;
    }

    /// The locations comments are attached to, in source order.
    pub(crate) fn set_node_locations(&mut self, locations: Vec<i32>) {
        self.node_locations = locations;
    }

    /// The location of the node that follows the one at `location` in the source, which holds the
    /// comments written between the two.
    pub(crate) fn next_node_location(&self, location: i32) -> Option<i32> {
        let index = self
            .node_locations
            .partition_point(|other| *other <= location);
        self.node_locations.get(index).copied()
    }

    /// `name` as written in the source, when the parser truncated it.
    pub(crate) fn source_identifier<'a>(&'a self, name: &'a str) -> &'a str {
        self.truncated_identifiers
            .get(name)
            .map_or(name, String::as_str)
    }

    pub(crate) fn token(&mut self, token: TokenKind) {
        // A comment held for a comma follows it. Other tokens closing the item before the comma,
        // a parenthesis or an alias for instance, are written first. A statement never ends on a
        // comma, so the terminator flushes what is left.
        let is_comma = matches!(token, TokenKind::COMMA);
        if matches!(token, TokenKind::SEMICOLON) {
            self.flush_comments_after_separator();
        }
        // A comment before the comma, `a /* c */, b`, is followed by a space meant for the next
        // token, which the comma doesn't take. With leading commas, the break before the comma
        // comes in between.
        if is_comma
            && let Some(index) = self
                .events
                .iter()
                .rposition(|event| !matches!(event, LayoutEvent::Line(_)))
            && matches!(self.events.get(index), Some(LayoutEvent::Space))
        {
            self.events.remove(index);
        }
        self.events.push(LayoutEvent::Token(token));
        if is_comma {
            self.flush_comments_after_separator();
        }
    }

    pub(crate) fn space(&mut self) {
        self.events.push(LayoutEvent::Space);
    }

    pub(crate) fn line(&mut self, line_type: LineType) {
        // With leading commas, the comma follows a line break: the comment ends the item's line.
        if matches!(self.config.comma_style, crate::CommaStyle::Leading) {
            self.flush_comments_after_separator();
        }

        if let Some(LayoutEvent::Line(previous)) = self.events.last_mut()
            && (matches!(&*previous, LineType::Hard) || matches!(&line_type, LineType::Hard))
        {
            *previous = LineType::Hard;
            return;
        }

        self.events.push(LayoutEvent::Line(line_type));
    }

    pub(crate) fn comment(&mut self, text: String, line_comment: bool) {
        self.flush_comments_after_separator();
        self.events
            .push(LayoutEvent::Comment { text, line_comment });
    }

    fn flush_comments_after_separator(&mut self) {
        for comment in std::mem::take(&mut self.comments_after_separator) {
            self.events.push(LayoutEvent::Space);
            self.events.push(LayoutEvent::Comment {
                text: comment.text,
                line_comment: true,
            });
            self.line(LineType::Hard);
        }
    }

    /// Emits and consumes comments that precede `location`, if any.
    pub(crate) fn take_leading_comments_at(&mut self, location: i32) {
        let Some(comments) = self.leading_comments.remove(&location) else {
            return;
        };

        for comment in comments {
            let line_comment = comment.line_comment;
            let multiline = comment.text.contains('\n');
            // A line comment written on a line of its own stays on one. Printed after a token,
            // it would follow that token on the next pass and attach to the node before it.
            if line_comment && comment.own_line {
                self.force_current_line_break();
            }
            self.comment(comment.text, line_comment);
            if line_comment || multiline {
                self.line(LineType::Hard);
            } else {
                self.space();
            }
        }
    }

    /// Emits leading comments before a leading list separator when they were written on their
    /// own line.
    ///
    /// With leading commas, the separator belongs visually to the following item. An own-line
    /// comment documenting that item must remain before the comma instead of becoming `, /* ... */`.
    pub(crate) fn take_own_line_leading_comments_at(&mut self, location: i32) -> bool {
        let Some(comments) = self.leading_comments.get(&location) else {
            return false;
        };
        if !comments.iter().any(|comment| comment.own_line) {
            return false;
        }

        // Checked above.
        let Some(comments) = self.leading_comments.remove(&location) else {
            return false;
        };
        self.force_current_line_break();

        for comment in comments {
            let line_comment = comment.line_comment;
            self.comment(comment.text, line_comment);
            self.line(LineType::Hard);
        }

        true
    }

    /// Emits and consumes the comments before `location` that were written before `keyword`,
    /// the way trailing comments of the previous node are emitted.
    pub(crate) fn take_comments_before_keyword_at(&mut self, location: i32, keyword: &str) {
        let Some(comments) = self.leading_comments.get_mut(&location) else {
            return;
        };
        let (before_keyword, rest): (Vec<_>, Vec<_>) = std::mem::take(comments)
            .into_iter()
            .partition(|comment| comment.before_keyword.as_deref() == Some(keyword));
        if rest.is_empty() {
            self.leading_comments.remove(&location);
        } else {
            *comments = rest;
        }
        self.emit_trailing_comments(before_keyword);
    }

    /// Emits and consumes the comments after `location` that were written before `keyword`, a
    /// keyword of the node at `location` after its first token, as in `true on /* c */ error`.
    pub(crate) fn take_trailing_comments_before_keyword_at(
        &mut self,
        location: i32,
        keyword: &str,
    ) {
        let Some(comments) = self.trailing_comments.get_mut(&location) else {
            return;
        };
        let (before_keyword, rest): (Vec<_>, Vec<_>) = std::mem::take(comments)
            .into_iter()
            .partition(|comment| comment.before_keyword.as_deref() == Some(keyword));
        if rest.is_empty() {
            self.trailing_comments.remove(&location);
        } else {
            *comments = rest;
        }
        self.emit_trailing_comments(before_keyword);
    }

    /// Emits and consumes the comments before `location` the way trailing comments of the previous
    /// node are emitted.
    pub(crate) fn take_leading_comments_as_trailing_at(&mut self, location: i32) {
        let comments = self.leading_comments.remove(&location).unwrap_or_default();
        self.emit_trailing_comments(comments);
    }

    /// Emits and consumes comments that follow `location`, if any.
    pub(crate) fn take_trailing_comments_at(&mut self, location: i32) {
        let comments = self.remove_trailing_comments_at(location);
        self.emit_trailing_comments(comments);
    }

    /// Consumes the comments that follow `location` without emitting them, so that the caller
    /// can emit them somewhere else with `emit_trailing_comments`.
    pub(crate) fn remove_trailing_comments_at(&mut self, location: i32) -> Vec<Comment> {
        self.trailing_comments.remove(&location).unwrap_or_default()
    }

    /// Puts back comments taken with `remove_trailing_comments_at`.
    pub(crate) fn restore_trailing_comments_at(&mut self, location: i32, comments: Vec<Comment>) {
        if !comments.is_empty() {
            self.trailing_comments.insert(location, comments);
        }
    }

    /// Emits comments that follow the node just emitted.
    pub(crate) fn emit_trailing_comments(&mut self, comments: Vec<Comment>) {
        for comment in comments {
            if comment.after_separator {
                self.comments_after_separator.push(comment);
                continue;
            }

            let line_comment = comment.line_comment;
            let multiline = comment.text.contains('\n');
            if comment.own_line {
                self.force_current_line_break();
            } else {
                self.space();
            }
            self.comment(comment.text, line_comment);
            if line_comment || multiline {
                self.line(LineType::Hard);
            } else {
                self.space();
            }
        }
    }

    pub(crate) fn pending_comments(&self) -> usize {
        self.leading_comments.values().map(Vec::len).sum::<usize>()
            + self.trailing_comments.values().map(Vec::len).sum::<usize>()
            + self
                .comments_before_case_end
                .values()
                .map(Vec::len)
                .sum::<usize>()
            + self.comments_ending_statement.len()
            + self.comments_after_separator.len()
    }

    fn force_current_line_break(&mut self) {
        match self.events.last_mut() {
            None => {}
            Some(LayoutEvent::Line(line_type)) => *line_type = LineType::Hard,
            Some(_) => self.line(LineType::Hard),
        }
    }

    pub(crate) fn group_start(&mut self) {
        self.events.push(LayoutEvent::GroupStart);
    }

    pub(crate) fn group_end(&mut self) {
        self.events.push(LayoutEvent::GroupEnd);
    }

    pub(crate) fn expression_group_end(&mut self) {
        // A comment after the final operand should not force the whole expression to expand.
        // Keep its suffix outside the group while preserving its position in the SQL.
        let suffix_start = self.events.len().checked_sub(3);
        if let Some(start) = suffix_start
            && matches!(
                self.events.get(start..),
                Some([
                    LayoutEvent::Space,
                    LayoutEvent::Comment {
                        line_comment: true,
                        ..
                    },
                    LayoutEvent::Line(LineType::Hard)
                ])
            )
        {
            self.events.insert(start, LayoutEvent::GroupEnd);
            return;
        }
        self.group_end();
    }

    pub(crate) fn indent_start(&mut self) {
        self.events.push(LayoutEvent::IndentStart);
    }

    pub(crate) fn indent_end(&mut self) {
        self.events.push(LayoutEvent::IndentEnd);
    }

    pub(crate) fn align_start(&mut self) {
        self.events.push(LayoutEvent::AlignStart);
    }

    pub(crate) fn align_end(&mut self) {
        self.events.push(LayoutEvent::AlignEnd);
    }
}
