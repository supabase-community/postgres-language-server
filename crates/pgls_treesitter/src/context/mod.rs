use std::{
    cmp,
    collections::{HashMap, HashSet},
};

use crate::{
    context::ancestors::ScopeTracker,
    helper, parts_of_reference_query,
    queries::{self, QueryResult, TreeSitterQueriesExecutor},
};
use pgls_query::Identifier;
use pgls_text_size::TextSize;

mod ancestors;

#[derive(Debug, PartialEq, Eq, Hash, Clone)]
pub enum WrappingClause<'a> {
    Select,
    Where,
    From,
    Join {
        on_node: Option<tree_sitter::Node<'a>>,
    },
    Update,
    Delete,
    /// The RETURNING clause of INSERT, UPDATE, DELETE, or MERGE.
    Returning,
    /// `MERGE INTO target USING source ON condition`.
    Merge,
    /// A `WHEN [NOT] MATCHED ... THEN` clause of MERGE.
    MergeWhen,
    ColumnDefinitions,
    /// `INHERITS (...)` of CREATE TABLE.
    TableInherits,
    Insert,
    AlterTable,
    DropTable,
    DropColumn,
    AlterColumn,
    RenameColumn,
    SetStatement,
    AlterRole,
    DropRole,
    RevokeStatement,
    GrantStatement,
    AlterDefaultPrivileges,

    CreatePolicy,
    AlterPolicy,
    DropPolicy,
    CheckOrUsingClause,
    /// ORDER BY of a query. That of a window or of the arguments of an aggregate belongs to the
    /// clause around it.
    OrderBy,
    /// GROUP BY, without HAVING.
    GroupBy,
    /// `CALL p(...)`.
    Call,
}

/// Whether `node` is the ORDER BY of a query rather than of a window or an aggregate, or a GROUP BY
/// whose HAVING isn't at `position`.
fn is_query_clause(node: tree_sitter::Node, position: usize) -> bool {
    match node.kind() {
        "order_by" => node
            .parent()
            .is_none_or(|parent| !matches!(parent.kind(), "window_specification" | "invocation")),
        "group_by" => {
            let mut cursor = node.walk();
            !node
                .children(&mut cursor)
                .any(|child| child.kind() == "group_by_having" && child.start_byte() <= position)
        }
        _ => false,
    }
}

/// A column of the statement. Both are names, see [`Identifier::name`].
#[derive(PartialEq, Eq, Hash, Debug, Clone)]
pub struct MentionedColumn {
    pub column: String,
    pub alias: Option<String>,
}

/// A table alias of the statement.
#[derive(Debug)]
struct TableAlias {
    /// The name of the schema, if the table is qualified with one.
    schema: Option<String>,
    /// The name of the table.
    table: String,
    /// The alias as written, like `"U"`.
    text: String,
    /// Where the alias starts in the statement.
    start: usize,
}

/// `old` or `new` in a RETURNING list, or the name that `RETURNING WITH (...)` gives them. Since
/// Postgres 18, they are the target row before and after the change.
#[derive(Debug)]
struct ReturningRowAlias {
    /// The name of the target table.
    table: String,
    /// Whether `WITH (...)` gives the name. Postgres only adds the default names `old` and `new`
    /// if no FROM item has that name.
    explicit: bool,
}

/// The name of a table or a function, see [`Identifier::name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectName {
    pub schema: Option<String>,
    pub name: String,
}

/// The named argument of a call that the cursor names, see
/// [`TreesitterContext::named_argument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedArgument {
    /// The called function.
    pub function: ObjectName,
    /// The number of positional arguments before it, which fill the first parameters.
    pub positional: usize,
    /// The names of the call's other named arguments, see [`Identifier::name`].
    pub given: Vec<String>,
}

/// We can map a few nodes, such as the "update" node, to actual SQL clauses.
/// That gives us a lot of insight for completions.
/// Other nodes, such as the "relation" node, gives us less but still
/// relevant information.
/// `WrappingNode` maps to such nodes.
///
/// Note: This is not the direct parent of the `node_under_cursor`, but the closest
/// *relevant* parent.
#[derive(Debug, PartialEq, Eq)]
pub enum WrappingNode {
    Relation,
    BinaryExpression,
    Assignment,
    List,
}

impl TryFrom<&str> for WrappingNode {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "relation" => Ok(Self::Relation),
            "assignment" => Ok(Self::Assignment),
            "binary_expression" => Ok(Self::BinaryExpression),
            "list" => Ok(Self::List),
            _ => {
                let message = format!("Unimplemented Relation: {value}");

                // Err on tests, so we notice that we're lacking an implementation immediately.
                if cfg!(test) {
                    panic!("{}", message);
                }

                Err(message)
            }
        }
    }
}

impl TryFrom<String> for WrappingNode {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_from(value.as_str())
    }
}

pub struct TreeSitterContextParams<'a> {
    pub position: TextSize,
    pub text: &'a str,
    pub tree: &'a tree_sitter::Tree,
    /// The `server_version_num` of the database, like `180000`, if known. Syntax that is newer
    /// than the server, like `old` and `new` in RETURNING, is only understood when it is
    /// unknown or new enough.
    pub server_version_num: Option<i64>,
}

#[derive(Debug)]
pub struct TreesitterContext<'a> {
    pub node_under_cursor: tree_sitter::Node<'a>,

    pub tree: &'a tree_sitter::Tree,
    pub text: &'a str,
    pub position: usize,
    /// The byte offset of the cursor as requested. `position` is moved onto the node before the
    /// cursor when the cursor is between nodes or at the end of the text.
    cursor: usize,
    /// Whether the cursor is right after a word to complete and before another token, see
    /// [`Self::to_complete`].
    completes_word: bool,
    /// See [`TreeSitterContextParams::server_version_num`].
    server_version_num: Option<i64>,

    /// Tuple containing up to two qualifiers for identifier-node under the cursor: (head, tail)
    ///
    /// The qualifiers represent different "parents" based on the context, for example:
    /// - `column` -> (None, None)
    /// - `table.column` -> (None, Some("table"))
    /// - `alias.column` -> (None, Some("alias"))
    /// - `schema.table` -> (None, Some("schema"))
    /// - `schema.table.column` -> (Some("schema"), Some("table"))
    /// - `table` -> (None, None)
    pub identifier_qualifiers: (Option<String>, Option<String>),

    pub wrapping_clause_type: Option<WrappingClause<'a>>,

    pub wrapping_node_kind: Option<WrappingNode>,

    /// Whether the cursor is on the name of a call, as in `upp|er(name)`. In its arguments, as
    /// in `upper(na|me)`, it isn't.
    pub is_invocation: bool,
    /// The innermost call whose arguments hold the cursor, `lower(...)` in `upper(lower(na|me))`.
    call: Option<tree_sitter::Node<'a>>,
    pub wrapping_statement_range: Option<tree_sitter::Range>,

    /// The keywords the grammar accepts at the cursor, without their `keyword_` prefix.
    pub possible_keywords_at_position: Vec<String>,
    pub previous_clause: Option<tree_sitter::Node<'a>>,
    pub current_clause: Option<tree_sitter::Node<'a>>,

    /// The names of the tables of the statement, by the name of their schema.
    mentioned_relations: HashMap<Option<String>, HashSet<String>>,
    /// The table aliases of the statement, by the name of the alias.
    mentioned_table_aliases: HashMap<String, TableAlias>,
    /// The names of the old and new row of the target table, by name, when the cursor is in a
    /// RETURNING list.
    returning_row_aliases: HashMap<String, ReturningRowAlias>,
    /// The relation whose columns can't be referenced at the cursor although the statement names
    /// it: the target or source of MERGE in a `WHEN` clause, or the target of INSERT in its
    /// `VALUES`.
    hidden_relation: Option<ObjectName>,
    /// The `order_by` or `group_by` node around the cursor, if that is the wrapping clause.
    sort_clause: Option<tree_sitter::Node<'a>>,
    /// The relations in the FROM clause of the query that `sort_clause` is in, by the names of
    /// their schema, if they are written with one, and of the relation.
    sorted_relations: HashSet<(Option<String>, String)>,
    /// See [`Self::named_argument`].
    named_argument: Option<NamedArgument>,
    mentioned_columns: HashMap<Option<WrappingClause<'a>>, HashSet<MentionedColumn>>,

    scope_tracker: ScopeTracker<'a>,

    /// See [`Self::before_cursor_matches_kind`]. Computed once: the completion filters ask for
    /// it per candidate, and each walk up the tree costs tree-sitter a search from the root.
    before_cursor_kind: Option<&'a str>,
    /// See [`Self::node_under_cursor_prev_sibling_kind`].
    node_under_cursor_prev_sibling_kind: Option<&'a str>,
}

/// The parts of a reference like `schema.table.column`: head, middle and name.
type ReferenceParts<'a> = (
    Option<tree_sitter::Node<'a>>,
    Option<tree_sitter::Node<'a>>,
    tree_sitter::Node<'a>,
);

/// Whether `position` is right after an unquoted name or keyword and at the start of a token that
/// is punctuation, as in `au|.users` or `tags|[1]`. Punctuation within a token, as in a string, a
/// number or a comment, isn't one.
fn is_word_before_token(tree: &tree_sitter::Tree, text: &str, position: usize) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let (Some(before), Some(after)) = (text.get(..position), text.get(position..)) else {
        return false;
    };
    let word = before.rsplit(|c| !is_word(c)).next().unwrap_or_default();
    word.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && after.starts_with(|c: char| c.is_ascii_punctuation() && !is_word(c))
        && helper::goto_node_at_position(tree, position)
            .is_some_and(|token| token.start_byte() == position)
}

impl<'a> TreesitterContext<'a> {
    pub fn new(params: TreeSitterContextParams<'a>) -> Self {
        Self::build(params, false)
    }

    /// The context to complete the word at the cursor. Other than with [`Self::new`], that is
    /// also the word right before a dot or another token, `au` in `from au|.users`: it is the
    /// node under the cursor, and what follows it doesn't qualify it.
    pub fn to_complete(params: TreeSitterContextParams<'a>) -> Self {
        let completes_word =
            is_word_before_token(params.tree, params.text, usize::from(params.position));
        Self::build(params, completes_word)
    }

    fn build(params: TreeSitterContextParams<'a>, completes_word: bool) -> Self {
        let mut ctx = Self {
            tree: params.tree,
            text: params.text,
            position: usize::from(params.position),
            cursor: usize::from(params.position),
            completes_word,
            server_version_num: params.server_version_num,
            node_under_cursor: params.tree.root_node(),
            identifier_qualifiers: (None, None),
            wrapping_clause_type: None,
            wrapping_node_kind: None,
            wrapping_statement_range: None,
            is_invocation: false,
            call: None,
            mentioned_relations: HashMap::new(),
            mentioned_table_aliases: HashMap::new(),
            returning_row_aliases: HashMap::new(),
            hidden_relation: None,
            sort_clause: None,
            sorted_relations: HashSet::new(),
            named_argument: None,
            mentioned_columns: HashMap::new(),
            scope_tracker: ScopeTracker::new(),

            possible_keywords_at_position: vec![],
            current_clause: None,
            previous_clause: None,
            before_cursor_kind: None,
            node_under_cursor_prev_sibling_kind: None,
        };

        ctx.gather_tree_context();
        ctx.sort_clause = ctx.find_sort_clause();
        ctx.gather_info_from_ts_queries();
        ctx.hidden_relation = ctx
            .find_insert_target_of_values()
            .or_else(|| ctx.find_hidden_merge_relation());
        ctx.named_argument = ctx.find_named_argument();
        ctx.gather_possible_keywords_at_position();
        ctx.check_previous_clause();
        ctx.check_current_clause();
        ctx.before_cursor_kind = ctx.find_before_cursor_kind();
        ctx.node_under_cursor_prev_sibling_kind = ctx
            .node_under_cursor
            .prev_sibling()
            .map(|sibling| sibling.kind());

        ctx
    }

    fn gather_info_from_ts_queries(&mut self) {
        let stmt_range = self.wrapping_statement_range.as_ref();
        let sql = self.text;

        let mut executor = TreeSitterQueriesExecutor::new(self.tree.root_node(), sql);

        executor.add_query_results::<queries::RelationMatch>();
        executor.add_query_results::<queries::TableAliasMatch>();
        executor.add_query_results::<queries::ReturningAliasMatch>();
        executor.add_query_results::<queries::SelectColumnMatch>();
        executor.add_query_results::<queries::InsertColumnMatch>();
        executor.add_query_results::<queries::WhereColumnMatch>();
        if self.sort_clause.is_some() {
            executor.add_query_results::<queries::DerivedRelationMatch>();
        }

        let mut returning_aliases = HashMap::new();

        for relation_match in executor.get_iter(stmt_range) {
            match relation_match {
                QueryResult::Relation(r) => {
                    let schema_name = r
                        .get_schema(sql)
                        .as_deref()
                        .map(|name| Identifier::new(name).name());
                    let table_name = Identifier::new(&r.get_table(sql)).name();

                    if self.is_in_sorted_from(r.table) {
                        self.sorted_relations
                            .insert((schema_name.clone(), table_name.clone()));
                    }

                    self.mentioned_relations
                        .entry(schema_name)
                        .and_modify(|s| {
                            s.insert(table_name.clone());
                        })
                        .or_insert(HashSet::from([table_name]));
                }

                QueryResult::DerivedRelation(derived) if self.is_in_sorted_from(derived.item) => {
                    self.sorted_relations.insert((None, derived.get_name(sql)));
                }

                QueryResult::TableAliases(table_alias_match) => {
                    let text = table_alias_match.get_alias(sql);
                    self.mentioned_table_aliases.insert(
                        Identifier::new(&text).name(),
                        TableAlias {
                            schema: table_alias_match
                                .get_schema(sql)
                                .as_deref()
                                .map(|name| Identifier::new(name).name()),
                            table: Identifier::new(&table_alias_match.get_table(sql)).name(),
                            text,
                            start: table_alias_match.alias.start_byte(),
                        },
                    );
                }

                // The names exist since Postgres 18, and only inside the RETURNING list.
                QueryResult::ReturningAliases(m)
                    if self
                        .server_version_num
                        .is_none_or(|version| version >= 180000)
                        && (m.returning.start_byte()..=m.returning.end_byte())
                            .contains(&self.position) =>
                {
                    if let Some(table) = m.get_table(sql) {
                        let table = Identifier::new(&table).name();
                        for alias in m.get_aliases(sql) {
                            returning_aliases.insert(
                                Identifier::new(&alias.text).name(),
                                ReturningRowAlias {
                                    table: table.clone(),
                                    explicit: alias.explicit,
                                },
                            );
                        }
                    }
                }

                QueryResult::SelectClauseColumns(c) => {
                    let mentioned = MentionedColumn {
                        column: Identifier::new(&c.get_column(sql)).name(),
                        alias: c
                            .get_alias(sql)
                            .as_deref()
                            .map(|name| Identifier::new(name).name()),
                    };

                    self.mentioned_columns
                        .entry(Some(WrappingClause::Select))
                        .and_modify(|s| {
                            s.insert(mentioned.clone());
                        })
                        .or_insert(HashSet::from([mentioned]));
                }

                QueryResult::WhereClauseColumns(c) => {
                    let mentioned = MentionedColumn {
                        column: Identifier::new(&c.get_column(sql)).name(),
                        alias: c
                            .get_alias(sql)
                            .as_deref()
                            .map(|name| Identifier::new(name).name()),
                    };

                    self.mentioned_columns
                        .entry(Some(WrappingClause::Where))
                        .and_modify(|s| {
                            s.insert(mentioned.clone());
                        })
                        .or_insert(HashSet::from([mentioned]));
                }

                QueryResult::InsertClauseColumns(c) => {
                    let mentioned = MentionedColumn {
                        column: Identifier::new(&c.get_column(sql)).name(),
                        alias: None,
                    };

                    self.mentioned_columns
                        .entry(Some(WrappingClause::Insert))
                        .and_modify(|s| {
                            s.insert(mentioned.clone());
                        })
                        .or_insert(HashSet::from([mentioned]));
                }
                _ => {}
            };
        }

        self.returning_row_aliases = returning_aliases;
    }

    fn get_ts_node_content(&self, ts_node: &tree_sitter::Node<'a>) -> Option<String> {
        let source = self.text;
        ts_node
            .utf8_text(source.as_bytes())
            .ok()
            .map(|txt| txt.into())
    }

    /// Whether the word to complete is followed by a dot, so that it qualifies a name, as in
    /// `au|.users`. See [`Self::to_complete`].
    pub fn completes_qualifier(&self) -> bool {
        self.completes_word && self.text.as_bytes().get(self.cursor) == Some(&b'.')
    }

    /// Whether the node under the cursor is a closed quoted identifier and the cursor follows its
    /// closing quote, as in `select "na"| from t`.
    pub fn cursor_after_closing_quote(&self) -> bool {
        self.cursor >= self.node_under_cursor.end_byte()
            && self
                .node_under_cursor
                .utf8_text(self.text.as_bytes())
                .is_ok_and(|text| text.len() > 1 && text.starts_with('"') && text.ends_with('"'))
    }

    pub fn get_node_under_cursor_content(&self) -> Option<String> {
        self.get_ts_node_content(&self.node_under_cursor)
    }

    fn gather_tree_context(&mut self) {
        let mut cursor = self.tree.root_node().walk();

        /*
         * The head node of any treesitter tree is always the "PROGRAM" node.
         *
         * We want to enter the next layer and focus on the child node that matches the user's cursor position.
         * If there is no node under the users position, however, the cursor won't enter the next level – it
         * will stay on the Program node.
         *
         * This might lead to an unexpected context or an endless loop.
         *
         * We'll therefore adjust the cursor position such that it meets the last node of the AST.
         * `select * from use           {}` becomes `select * from use{}`.
         *
         * The same goes for a word right before a cast or an operator: in `select u{}::text`, the
         * word is `u` and not `::`, and in `greet(wh{}=> 'x')` it is `wh`.
         */
        let current_node = cursor.node();

        // The position is a byte offset. The characters we look for are ASCII, and no byte of a
        // multibyte character is ASCII, so comparing the byte is enough.
        if self
            .text
            .as_bytes()
            .get(self.position)
            .is_some_and(|b| b.is_ascii_whitespace() || b";),(:=".contains(b))
            || self.completes_word
        {
            self.position = cmp::min(
                self.position.saturating_sub(1),
                self.text.len().saturating_sub(1),
            );
        } else {
            self.position = cmp::min(self.position, self.text.len().saturating_sub(1));
        }

        cursor.goto_first_child_for_byte(self.position);

        self.gather_context_from_node(cursor, current_node);
    }

    /// Walks down from `cursor`'s node to the node under the cursor, one tree level per iteration.
    /// A loop, since tree-sitter doesn't bound the depth of its trees: `a + a + ... + a` nests one
    /// level per operator.
    fn gather_context_from_node(
        &mut self,
        mut cursor: tree_sitter::TreeCursor<'a>,
        mut parent_node: tree_sitter::Node<'a>,
    ) {
        loop {
            let current_node = cursor.node();

            let parent_node_kind = parent_node.kind();
            let current_node_kind = current_node.kind();

            if ["comment", "marginalia"].contains(&current_node_kind) {
                return;
            }

            self.scope_tracker.register(current_node, self.position);

            // prevent an endless loop – this can happen with ERROR nodes
            if current_node_kind == parent_node_kind
                && ["ERROR", "program"].contains(&parent_node_kind)
            {
                self.node_under_cursor = current_node;
                return;
            }

            match current_node_kind {
                "statement" | "subquery" => {
                    self.wrapping_statement_range = Some(current_node.range());
                }

                "object_reference" | "column_reference" => {
                    if let Some((head, middle, _)) =
                        parts_of_reference_query(current_node, self.text)
                            .map(|parts| self.parts_to_cursor(parts))
                    {
                        self.identifier_qualifiers = (
                            head.and_then(|h| self.get_ts_node_content(&h)),
                            middle.and_then(|m| self.get_ts_node_content(&m)),
                        );
                    }
                }

                "table_reference" | "type_reference" | "function_reference" => {
                    if let Some((_, middle, _)) = parts_of_reference_query(current_node, self.text)
                        .map(|parts| self.parts_to_cursor(parts))
                    {
                        self.identifier_qualifiers =
                            (None, middle.and_then(|m| self.get_ts_node_content(&m)));
                    }
                }

                "relation" | "binary_expression" | "assignment" => {
                    self.wrapping_node_kind = current_node_kind.try_into().ok();
                }

                "list" => {
                    if current_node
                        .prev_sibling()
                        .is_none_or(|n| n.kind() != "keyword_values")
                    {
                        self.wrapping_node_kind = current_node_kind.try_into().ok();
                    }
                }

                "insert_columns" => {
                    self.wrapping_node_kind = Some(WrappingNode::List);
                }

                // Only the name: the arguments are values, unless they are a call of their own.
                "invocation" => {
                    let mut children = current_node.walk();
                    self.is_invocation = current_node
                        .children(&mut children)
                        .find(|child| child.kind() == "(")
                        .is_none_or(|paren| self.position <= paren.start_byte());
                    if !self.is_invocation {
                        self.call = Some(current_node);
                    }
                }

                _ => {
                    if let Some(clause_type) =
                        self.get_wrapping_clause_from_current_node(current_node, &mut cursor)
                    {
                        self.wrapping_clause_type = Some(clause_type);
                    }
                }
            }

            // We have arrived at the leaf node. That's also the case if no child contains the
            // cursor, like the word that tree-sitter skipped in the `ERROR` of `analyze (word)`.
            if current_node
                .first_child_for_byte(self.position)
                .is_none_or(|child| child.start_byte() > self.position)
            {
                self.node_under_cursor = current_node;
                return;
            }

            // The check above found that child, so the cursor goes one level down, and the loop
            // ends at the latest at a leaf.
            if cursor.goto_first_child_for_byte(self.position).is_none() {
                self.node_under_cursor = current_node;
                return;
            }
            parent_node = current_node;
        }
    }

    /// The parts of a reference up to the word to complete: `users` in `auth.users|.id` has the
    /// qualifier `auth`, and `id` is no part of the name.
    fn parts_to_cursor(&self, parts: ReferenceParts<'a>) -> ReferenceParts<'a> {
        let at_cursor = |node: &tree_sitter::Node| node.end_byte() == self.cursor;
        match parts {
            (Some(head), _, _) if self.completes_word && at_cursor(&head) => (None, None, head),
            (head, Some(middle), _) if self.completes_word && at_cursor(&middle) => {
                (None, head, middle)
            }
            parts => parts,
        }
    }

    fn get_wrapping_clause_from_current_node(
        &self,
        node: tree_sitter::Node<'a>,
        cursor: &mut tree_sitter::TreeCursor<'a>,
    ) -> Option<WrappingClause<'a>> {
        match node.kind() {
            "where" => Some(WrappingClause::Where),
            "update" => Some(WrappingClause::Update),
            "select" => Some(WrappingClause::Select),
            "delete_statement" => Some(WrappingClause::Delete),
            "returning" => Some(WrappingClause::Returning),
            "merge" => Some(WrappingClause::Merge),
            "when_clause" => Some(WrappingClause::MergeWhen),
            "from" => Some(WrappingClause::From),
            "drop_table" => Some(WrappingClause::DropTable),
            "alter_role" => Some(WrappingClause::AlterRole),
            "drop_role" => Some(WrappingClause::DropRole),
            "drop_column" => Some(WrappingClause::DropColumn),
            "alter_column" => Some(WrappingClause::AlterColumn),
            "rename_column" => Some(WrappingClause::RenameColumn),
            "alter_table" => Some(WrappingClause::AlterTable),
            "set_statement" => Some(WrappingClause::SetStatement),
            "revoke_statement" => Some(WrappingClause::RevokeStatement),
            "grant_statement" => Some(WrappingClause::GrantStatement),
            "alter_default_privileges" => Some(WrappingClause::AlterDefaultPrivileges),
            "column_definitions" => Some(WrappingClause::ColumnDefinitions),
            "table_inherits" => Some(WrappingClause::TableInherits),
            "create_policy" => Some(WrappingClause::CreatePolicy),
            "alter_policy" => Some(WrappingClause::AlterPolicy),
            "drop_policy" => Some(WrappingClause::DropPolicy),
            "check_or_using_clause" => Some(WrappingClause::CheckOrUsingClause),
            "insert" => Some(WrappingClause::Insert),
            "call_statement" => Some(WrappingClause::Call),
            "order_by" if is_query_clause(node, self.position) => Some(WrappingClause::OrderBy),
            "group_by" if is_query_clause(node, self.position) => Some(WrappingClause::GroupBy),
            "join" => {
                // sadly, we need to manually iterate over the children –
                // `node.child_by_field_id(..)` does not work as expected
                let mut on_node = None;
                for child in node.children(cursor) {
                    if child.kind() == "keyword_on" {
                        on_node = Some(child);
                    }
                }
                cursor.goto_parent();
                Some(WrappingClause::Join { on_node })
            }
            _ => None,
        }
    }

    fn find_sort_clause(&self) -> Option<tree_sitter::Node<'a>> {
        if !matches!(
            self.wrapping_clause_type,
            Some(WrappingClause::OrderBy | WrappingClause::GroupBy)
        ) {
            return None;
        }
        let mut node = Some(self.node_under_cursor);
        while let Some(current) = node.filter(|node| !is_query_clause(*node, self.position)) {
            node = current.parent();
        }
        node
    }

    /// The SELECT that ORDER BY or GROUP BY around the cursor belongs to. ORDER BY of a set
    /// operation takes the names of the first one, and GROUP BY is of the last one before it.
    fn sorted_select(&self) -> Option<tree_sitter::Node<'a>> {
        let clause = self.sort_clause?;
        let query = clause.parent()?;
        let mut cursor = query.walk();
        let mut selects = query
            .children(&mut cursor)
            .filter(|child| child.kind() == "select" && child.start_byte() < clause.start_byte());
        match clause.kind() {
            "group_by" => selects.last(),
            _ => selects.next(),
        }
    }

    /// Whether `node` is in a FROM item of the query of `sort_clause`, and not of a query in it.
    fn is_in_sorted_from(&self, node: tree_sitter::Node<'a>) -> bool {
        let (Some(clause), Some(select)) = (self.sort_clause, self.sorted_select()) else {
            return false;
        };
        if !(select.end_byte()..clause.start_byte()).contains(&node.start_byte()) {
            return false;
        }
        let mut in_relation = false;
        let mut parent = Some(node);
        while let Some(current) = parent {
            match current.kind() {
                "relation" => in_relation = true,
                "statement" | "subquery" | "insert" => {
                    return in_relation && Some(current) == clause.parent();
                }
                _ => {}
            }
            parent = current.parent();
        }
        false
    }

    /// Whether the relation is in the FROM clause of the query that is sorted or grouped at the
    /// cursor, see [`WrappingClause::OrderBy`]. Both are names, see [`Identifier::name`].
    pub fn is_sorted_relation(&self, schema: &str, name: &str) -> bool {
        self.sorted_relations
            .iter()
            .any(|(from_schema, from_name)| {
                from_name == name && from_schema.as_deref().is_none_or(|from| from == schema)
            })
    }

    /// Whether the cursor is in the ORDER BY of a set operation like UNION, which only takes the
    /// output columns of its first query, by name.
    pub fn sorts_set_operation(&self) -> bool {
        let Some(query) = self
            .sort_clause
            .filter(|clause| clause.kind() == "order_by")
            .and_then(|clause| clause.parent())
        else {
            return false;
        };
        let mut cursor = query.walk();
        query.children(&mut cursor).any(|child| {
            matches!(
                child.kind(),
                "keyword_union" | "keyword_intersect" | "keyword_except"
            )
        })
    }

    /// Whether the word under the cursor is a whole item of ORDER BY or GROUP BY, which can name
    /// an output column. In an expression, a name is a column of FROM.
    pub fn is_sort_item(&self) -> bool {
        let Some(clause) = self.sort_clause else {
            return false;
        };
        let item = match self.node_under_cursor.kind() {
            "literal" => Some(self.node_under_cursor),
            _ => self
                .node_under_cursor
                .parent()
                .filter(|parent| parent.kind() == "object_reference"),
        };
        let parent = item.and_then(|item| item.parent());
        !self.has_any_qualifier()
            && match clause.kind() {
                "group_by" => parent == Some(clause),
                _ => parent.is_some_and(|target| {
                    target.kind() == "order_target" && target.parent() == Some(clause)
                }),
            }
    }

    /// The text of the query that is sorted or grouped at the cursor, up to that clause.
    pub fn sorted_query(&self) -> Option<&'a str> {
        self.text
            .get(self.sorted_select()?.start_byte()..self.sort_clause?.start_byte())
    }

    /// The WITH clause of the nearest query around the cursor that has one, up to the CTE that
    /// the cursor is in, if any.
    pub fn with_clause(&self) -> Option<&'a str> {
        let mut node = Some(self.node_under_cursor);
        while let Some(query) = node {
            let mut cursor = query.walk();
            if let Some(cte) = query
                .children(&mut cursor)
                .find(|child| child.kind() == "cte")
            {
                if cte.end_byte() <= self.position {
                    return self.text.get(cte.byte_range());
                }
                let mut cursor = cte.walk();
                return cte
                    .children(&mut cursor)
                    .filter(|child| {
                        child.kind() == "with_query" && child.end_byte() <= self.position
                    })
                    .last()
                    .and_then(|last| self.text.get(cte.start_byte()..last.end_byte()));
            }
            node = query.parent();
        }
        None
    }

    fn check_current_clause(&mut self) {
        self.current_clause = helper::goto_closest_unfinished_parent_clause(self.node_under_cursor);
    }

    fn check_previous_clause(&mut self) {
        if let Some(previous_leaf) = helper::goto_previous_leaf(self.node_under_cursor) {
            self.previous_clause = helper::goto_closest_unfinished_parent_clause(previous_leaf);
        };
    }

    fn gather_possible_keywords_at_position(&mut self) {
        let parse_state = match self.node_under_cursor.child(0) {
            Some(first) if self.node_under_cursor.kind() == "ERROR" => first.parse_state(),
            _ => self.node_under_cursor.parse_state(),
        };

        // The tree's own language: its names are owned here, since the lookahead iterator lends
        // them only while it lives.
        if let Some(mut lookahead_iterator) = self.tree.language().lookahead_iterator(parse_state) {
            self.possible_keywords_at_position = lookahead_iterator
                .iter_names()
                .filter_map(|kw| kw.strip_prefix("keyword_"))
                .map(str::to_owned)
                .collect();
        }
    }

    /// Whether the node before the cursor is of one of `kinds`: the previous sibling of the node
    /// under the cursor, or of its closest ancestor that has one.
    pub fn before_cursor_matches_kind(&self, kinds: &[&'static str]) -> bool {
        self.before_cursor_kind
            .is_some_and(|kind| kinds.contains(&kind))
    }

    /// The kind of the previous sibling of the node under the cursor.
    pub fn node_under_cursor_prev_sibling_kind(&self) -> Option<&'a str> {
        self.node_under_cursor_prev_sibling_kind
    }

    /// See [`Self::before_cursor_matches_kind`]. Cost: O(depth of the node under the cursor)
    /// sibling lookups, each a search down from the root in tree-sitter.
    fn find_before_cursor_kind(&self) -> Option<&'a str> {
        let mut current = self.node_under_cursor;

        // move up to the parent until we're at top OR we have a prev sibling
        while current.prev_sibling().is_none()
            && let Some(parent) = current.parent()
        {
            current = parent;
        }

        current.prev_sibling().map(|sibling| sibling.kind())
    }

    /// Verifies whether the node_under_cursor has the passed in ancestors in the right order.
    /// Note that you need to pass in the ancestors in the order as they would appear in the tree:
    ///
    /// If the tree shows `relation > object_reference > any_identifier`
    /// you need to pass `&["relation", "object_reference", "any_identifier"]`.
    pub fn history_ends_with(&self, expected_ancestors: &[&'static str]) -> bool {
        self.scope_tracker
            .current()
            .ancestors
            .history_ends_with(expected_ancestors)
    }

    /// Returns true if the node under the cursor matches the field_name OR has a parent that matches the field_name.
    pub fn node_under_cursor_is_within_field(&self, names: &[&'static str]) -> bool {
        self.scope_tracker
            .current()
            .ancestors
            .is_within_one_of_fields(names)
    }

    /// The names of the tables of the statement in the schema with the name `schema`, or of
    /// those without a schema for `None`.
    pub fn get_mentioned_relations(&self, schema: &Option<String>) -> Option<&HashSet<String>> {
        self.mentioned_relations.get(schema)
    }

    /// The target of the INSERT whose `VALUES` the cursor is in, outside of a subquery. The values
    /// can't reference it.
    fn find_insert_target_of_values(&self) -> Option<ObjectName> {
        let mut node = self.node_under_cursor;
        // Ends: each step goes to the parent.
        while node.kind() != "insert_values" {
            if node.kind() == "subquery" {
                return None;
            }
            node = node.parent()?;
        }
        // The `VALUES` of MERGE are in a `merge_insert`.
        let insert = node.parent().filter(|node| node.kind() == "insert")?;
        self.relation_after(insert, "keyword_into")
    }

    /// The table that `statement` names right after `keyword`.
    fn relation_after(
        &self,
        statement: tree_sitter::Node<'a>,
        keyword: &str,
    ) -> Option<ObjectName> {
        let mut cursor = statement.walk();
        let children: Vec<_> = statement.children(&mut cursor).collect();
        let position = children.iter().position(|child| child.kind() == keyword)?;
        let reference = children
            .get(position + 1)
            .filter(|child| child.kind() == "table_reference")?;
        let (_, schema, name) = parts_of_reference_query(*reference, self.text)?;
        Some(ObjectName {
            schema: schema
                .and_then(|schema| self.get_ts_node_content(&schema))
                .map(|schema| Identifier::new(&schema).name()),
            name: Identifier::new(&self.get_ts_node_content(&name)?).name(),
        })
    }

    /// Which relation of MERGE the `WHEN` clause under the cursor can't see. Like Postgres'
    /// `setNamespaceForMergeWhen`, `NOT MATCHED [BY TARGET]` only sees the source, and
    /// `NOT MATCHED BY SOURCE` only the target. The target columns of `INSERT (...)` and
    /// `UPDATE SET` are those of the target. If target and source are the same table, its
    /// columns stay visible.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_merge.c#L52
    fn find_hidden_merge_relation(&self) -> Option<ObjectName> {
        let mut when_clause = Some(self.node_under_cursor);
        while let Some(node) = when_clause.filter(|node| node.kind() != "when_clause") {
            when_clause = node.parent();
        }
        let when_clause = when_clause?;
        let merge = {
            let parent = when_clause.parent()?;
            let mut cursor = parent.walk();
            parent
                .children(&mut cursor)
                .find(|child| child.kind() == "merge")?
        };
        let target = self.relation_after(merge, "keyword_into");
        let source = self.relation_after(merge, "keyword_using");
        if target.is_some() && target == source {
            return None;
        }

        let is_target_column = self.node_under_cursor.kind() == "column_identifier";
        let mut cursor = when_clause.walk();
        let kinds: Vec<&str> = when_clause
            .children(&mut cursor)
            .map(|child| child.kind())
            .collect();
        let not_matched = kinds.contains(&"keyword_not");
        let by_source = kinds.contains(&"keyword_source");
        if is_target_column || (not_matched && by_source) {
            source
        } else if not_matched {
            target
        } else {
            None
        }
    }

    /// Whether the cursor is in a `WHEN` clause of MERGE or in the `VALUES` of INSERT that can't see
    /// the columns of the table `schema.table`. Both are names, see [`Identifier::name`].
    pub fn is_hidden_relation(&self, schema: &str, table: &str) -> bool {
        self.hidden_relation.as_ref().is_some_and(|hidden| {
            hidden.name == table && hidden.schema.as_deref().is_none_or(|s| s == schema)
        })
    }

    /// The named argument that the cursor names, of `greet` in `greet(wh| => 'x')`. The grammar
    /// has no named arguments (`a => x` parses as `a = > x`, `a := x` as a word and an error),
    /// so the `=>` or `:=` after the word marks one, and the word has to start an argument of
    /// the innermost call: in `greet((wh| => 'x'))` it doesn't. After another argument, `a :=`
    /// is an ERROR among the arguments.
    ///
    /// The call's arguments tell which parameters it already gives: Postgres assigns the
    /// positional arguments to the first parameters, then the named ones by name
    /// ([`MatchNamedCall`]).
    ///
    /// [`MatchNamedCall`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1585
    pub fn named_argument(&self) -> Option<&NamedArgument> {
        self.named_argument.as_ref()
    }

    fn find_named_argument(&self) -> Option<NamedArgument> {
        let call = self.call.filter(|_| !self.is_invocation)?;
        let word = self.node_under_cursor;
        if word.kind() != "any_identifier" {
            return None;
        }

        // The arguments, in order: those that start after `(` or `,`.
        let mut cursor = call.walk();
        let mut errors = call.walk();
        let mut arguments: Vec<tree_sitter::Node<'a>> = call
            .children_by_field_name("parameter", &mut cursor)
            .chain(
                call.children(&mut errors)
                    .filter(|child| child.kind() == "ERROR"),
            )
            .filter(|argument| {
                argument
                    .prev_sibling()
                    .is_some_and(|before| matches!(before.kind(), "(" | ","))
            })
            .collect();
        arguments.sort_by_key(|argument| argument.start_byte());
        arguments.dedup_by_key(|argument| argument.start_byte());
        let current = arguments
            .iter()
            .position(|argument| argument.start_byte() == word.start_byte())?;
        self.argument_name(*arguments.get(current)?)?;

        let mut positional = 0;
        let mut given = Vec::new();
        for (index, argument) in arguments.iter().enumerate() {
            match self.argument_name(*argument) {
                Some(name) if index != current => {
                    given.push(Identifier::new(&self.get_ts_node_content(&name)?).name());
                }
                Some(_) => {}
                None if index < current => positional += 1,
                None => {}
            }
        }

        let mut cursor = call.walk();
        let reference = call
            .children(&mut cursor)
            .find(|child| child.kind() == "function_reference")?;
        let (_, schema, name) = parts_of_reference_query(reference, self.text)?;
        Some(NamedArgument {
            function: ObjectName {
                schema: schema
                    .and_then(|schema| self.get_ts_node_content(&schema))
                    .map(|schema| Identifier::new(&schema).name()),
                name: Identifier::new(&self.get_ts_node_content(&name)?).name(),
            },
            positional,
            given,
        })
    }

    /// The name of `argument`, an argument of a call, if it is a named argument: the word it
    /// starts with, if `=>` or `:=` follows it. The grammar reads a quoted name as a literal.
    fn argument_name(&self, argument: tree_sitter::Node<'a>) -> Option<tree_sitter::Node<'a>> {
        let start = argument.start_byte();
        let quoted = self.text.get(start..)?.starts_with('"');
        let mut name = argument.descendant_for_byte_range(start, start)?;
        while !(name.kind() == "any_identifier" || quoted && name.kind() == "literal") {
            name = name
                .parent()
                .filter(|parent| parent.start_byte() == start)?;
        }
        let after_name = self.text.get(name.end_byte()..)?.trim_start();
        (after_name.starts_with("=>") || after_name.starts_with(":=")).then_some(name)
    }

    /// The name of the table that the alias with the name `alias` stands for.
    pub fn get_mentioned_table_for_alias(&self, alias: &str) -> Option<&String> {
        let returning = self.returning_row_aliases.get(alias);
        if let Some(returning) = returning.filter(|returning| returning.explicit) {
            return Some(&returning.table);
        }
        self.mentioned_table_aliases
            .get(alias)
            .map(|alias| &alias.table)
            .or(returning.map(|returning| &returning.table))
    }

    /// An alias of the table `schema_name.table_name`, as written. An alias of a table that
    /// names the same schema comes first, then one of a table without a schema. Of several, like
    /// in a self-join, the first in the statement.
    pub fn get_used_alias_for_table(&self, schema_name: &str, table_name: &str) -> Option<String> {
        let first = |schema: Option<&str>| {
            self.mentioned_table_aliases
                .values()
                .filter(|alias| alias.table == table_name && alias.schema.as_deref() == schema)
                .min_by_key(|alias| alias.start)
        };
        first(Some(schema_name))
            .or_else(|| first(None))
            .map(|alias| alias.text.clone())
    }

    pub fn get_mentioned_columns(
        &self,
        clause: &Option<WrappingClause<'a>>,
    ) -> Option<&HashSet<MentionedColumn>> {
        self.mentioned_columns.get(clause)
    }

    pub fn has_any_mentioned_relations(&self) -> bool {
        !self.mentioned_relations.is_empty()
    }

    pub fn has_mentioned_table_aliases(&self) -> bool {
        !self.mentioned_table_aliases.is_empty()
    }

    pub fn has_mentioned_columns(&self) -> bool {
        !self.mentioned_columns.is_empty()
    }

    /// Returns the name of the head qualifier (leftmost), see [`Identifier::name`].
    /// For `schema.table.<column>`: returns `Some("schema")`
    /// For `table.<column>`: returns `None`
    pub fn head_qualifier_sanitized(&self) -> Option<String> {
        self.identifier_qualifiers
            .0
            .as_deref()
            .map(|name| Identifier::new(name).name())
    }

    /// Returns the name of the tail qualifier (rightmost), see [`Identifier::name`].
    /// For `schema.table.<column>`: returns `Some("table")`
    /// For `table.<column>`: returns `Some("table")`
    pub fn tail_qualifier_sanitized(&self) -> Option<String> {
        self.identifier_qualifiers
            .1
            .as_deref()
            .map(|name| Identifier::new(name).name())
    }

    /// Returns true if there is at least one qualifier present
    pub fn has_any_qualifier(&self) -> bool {
        match self.identifier_qualifiers {
            (Some(_), Some(_)) => true,
            (None, Some(_)) => true,
            (None, None) => false,

            (Some(_), None) => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::context::{TreeSitterContextParams, TreesitterContext, WrappingClause};

    use pgls_test_utils::QueryWithCursorPosition;

    fn get_tree(input: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .expect("Couldn't set language");

        parser.parse(input, None).expect("Unable to parse tree")
    }

    #[test]
    fn possible_keywords_are_owned_and_have_no_prefix() {
        let sql = "select * ";
        let tree = get_tree(sql);
        let keywords = TreesitterContext::new(TreeSitterContextParams {
            position: u32::try_from(sql.len()).expect("short").into(),
            text: sql,
            tree: &tree,
            server_version_num: None,
        })
        .possible_keywords_at_position;
        // The names outlive the lookahead iterator and the tree they came from.
        drop(tree);
        assert!(keywords.iter().any(|kw| kw == "from"), "{keywords:?}");
        assert!(keywords.iter().all(|kw| !kw.starts_with("keyword_")));
    }

    /// To complete a word, it is under the cursor whatever follows it, and only what is before it
    /// qualifies it.
    #[test]
    fn completes_the_word_before_punctuation() {
        type Qualifiers = (Option<&'static str>, Option<&'static str>);
        let cases: [(&str, &str, Qualifiers); 12] = [
            ("select * from au|.users", "au", (None, None)),
            ("select a|.b.c from a.b", "a", (None, None)),
            ("select a.b|.c from a.b", "b", (None, Some("a"))),
            ("select a.b.c|+1 from a.b", "c", (Some("a"), Some("b"))),
            ("select é|.id from é", "é", (None, None)),
            ("select tags|[1] from t", "tags", (None, None)),
            ("select t.tags|[1] from t", "tags", (None, Some("t"))),
            ("select a|->'b' from t", "a", (None, None)),
            ("select a|, b from t", "a", (None, None)),
            // Not at the end of a word, or not before a token.
            ("select u.|* from u", "*", (None, None)),
            ("select au.|users from au", "users", (None, Some("au"))),
            ("select 'a|.b' from t", "'a.b'", (None, None)),
        ];
        for (sql, expected, (head, tail)) in cases {
            let cursor = sql.find('|').expect("a cursor");
            let text = sql.replacen('|', "", 1);
            let tree = get_tree(&text);
            let ctx = TreesitterContext::to_complete(TreeSitterContextParams {
                position: u32::try_from(cursor).expect("short").into(),
                text: &text,
                tree: &tree,
                server_version_num: None,
            });
            assert_eq!(
                ctx.get_node_under_cursor_content().as_deref(),
                Some(expected),
                "{sql}"
            );
            assert_eq!(ctx.head_qualifier_sanitized().as_deref(), head, "{sql}");
            assert_eq!(ctx.tail_qualifier_sanitized().as_deref(), tail, "{sql}");
        }
    }

    #[test]
    fn identifies_clauses() {
        let test_cases = vec![
            (
                format!(
                    "Select {}* from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Select,
            ),
            (
                format!(
                    "Select * from u{};",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::From,
            ),
            (
                format!(
                    "Select {}* from users where n = 1;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Select,
            ),
            (
                format!(
                    "Select * from users where {}n = 1;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Where,
            ),
            (
                format!(
                    "update users set u{} = 1 where n = 2;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Update,
            ),
            (
                format!(
                    "update users set u = 1 where n{} = 2;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Where,
            ),
            (
                format!(
                    "delete{} from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::Delete,
            ),
            (
                format!(
                    "delete from {}users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::From,
            ),
            (
                format!(
                    "select name, age, location from public.u{}sers",
                    QueryWithCursorPosition::cursor_marker()
                ),
                WrappingClause::From,
            ),
        ];

        for (query, expected_clause) in test_cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());

            let params = TreeSitterContextParams {
                position: (position as u32).into(),
                text: &text,
                tree: &tree,
                server_version_num: None,
            };

            let ctx = TreesitterContext::new(params);

            assert_eq!(ctx.wrapping_clause_type, Some(expected_clause));
        }
    }

    #[test]
    fn finds_the_quoted_table_of_an_alias() {
        let test_cases = vec![
            (
                r#"select u.id from public."users" u where u.id = 1;"#,
                "users",
            ),
            (
                r#"select s.n from sales."Счета" as s where s.n = 1;"#,
                "Счета",
            ),
            (r#"select u.id from users u where u.id = 1;"#, "users"),
        ];

        for (query, expected_table) in test_cases {
            let tree = get_tree(query);

            let params = TreeSitterContextParams {
                position: 0.into(),
                text: query,
                tree: &tree,
                server_version_num: None,
            };

            let ctx = TreesitterContext::new(params);
            let alias = &query[7..8];

            assert_eq!(
                ctx.get_mentioned_table_for_alias(alias).map(String::as_str),
                Some(expected_table),
                "{query}"
            );
        }
    }

    #[test]
    fn uses_the_first_alias_of_a_table() {
        let query = "select 1 from emp e1 join emp e2 on true join emp e3 on e2.id = e3.id;";
        let tree = get_tree(query);
        // The aliases are kept in a hash map, so that a choice by its order would differ between
        // contexts.
        for _ in 0..16 {
            let ctx = TreesitterContext::new(TreeSitterContextParams {
                position: 0.into(),
                text: query,
                tree: &tree,
                server_version_num: None,
            });
            assert_eq!(
                ctx.get_used_alias_for_table("public", "emp").as_deref(),
                Some("e1")
            );
        }
    }

    #[test]
    fn identifies_schema() {
        let test_cases = vec![
            (
                format!(
                    "Select * from private.u{}",
                    QueryWithCursorPosition::cursor_marker()
                ),
                Some("private"),
            ),
            (
                format!(
                    "Select * from private.u{}sers()",
                    QueryWithCursorPosition::cursor_marker()
                ),
                Some("private"),
            ),
            (
                format!(
                    "Select * from u{}sers",
                    QueryWithCursorPosition::cursor_marker()
                ),
                None,
            ),
            (
                format!(
                    "Select * from u{}sers()",
                    QueryWithCursorPosition::cursor_marker()
                ),
                None,
            ),
        ];

        for (query, expected_schema) in test_cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());
            let params = TreeSitterContextParams {
                position: (position as u32).into(),
                text: &text,
                tree: &tree,
                server_version_num: None,
            };

            let ctx = TreesitterContext::new(params);

            assert_eq!(
                ctx.identifier_qualifiers.1,
                expected_schema.map(|f| f.to_string())
            );
        }
    }

    #[test]
    fn identifies_invocation() {
        let test_cases = vec![
            (
                format!(
                    "Select * from u{}sers",
                    QueryWithCursorPosition::cursor_marker()
                ),
                false,
            ),
            (
                format!(
                    "Select * from u{}sers()",
                    QueryWithCursorPosition::cursor_marker()
                ),
                true,
            ),
            (
                format!("Select cool{};", QueryWithCursorPosition::cursor_marker()),
                false,
            ),
            (
                format!("Select cool{}();", QueryWithCursorPosition::cursor_marker()),
                true,
            ),
            (
                format!(
                    "Select upp{}ercase as title from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                false,
            ),
            (
                format!(
                    "Select upp{}ercase(name) as title from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                true,
            ),
            // The arguments are values, unless they are a call of their own.
            (
                format!(
                    "Select uppercase(na{}me) as title from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                false,
            ),
            (
                format!(
                    "Select uppercase(low{}er(name)) as title from users;",
                    QueryWithCursorPosition::cursor_marker()
                ),
                true,
            ),
        ];

        for (query, is_invocation) in test_cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());
            let params = TreeSitterContextParams {
                position: (position as u32).into(),
                text: text.as_str(),
                tree: &tree,
                server_version_num: None,
            };

            let ctx = TreesitterContext::new(params);

            assert_eq!(ctx.is_invocation, is_invocation);
        }
    }

    #[test]
    fn identifies_named_arguments() {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let test_cases = [
            (
                format!("select greet(wh{cursor} => 'x')"),
                Some((None, "greet")),
            ),
            (
                format!("select greet(wh{cursor}=> 'x')"),
                Some((None, "greet")),
            ),
            (
                format!("select greet('x', lo{cursor} := true)"),
                Some((None, "greet")),
            ),
            (
                format!(r#"select "Public".greet(wh{cursor} => 'x')"#),
                Some((Some("Public"), "greet")),
            ),
            (
                format!("select upper(greet(wh{cursor} => 'x'))"),
                Some((None, "greet")),
            ),
            // A value, not a name.
            (format!("select greet(wh{cursor})"), None),
            (format!("select greet(who => wh{cursor})"), None),
            (format!("select greet((wh{cursor} => 'x'))"), None),
            (format!("select greet{cursor}(wh => 'x')"), None),
        ];

        for (query, expected) in test_cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());
            let ctx = TreesitterContext::new(TreeSitterContextParams {
                position: (position as u32).into(),
                text: text.as_str(),
                tree: &tree,
                server_version_num: None,
            });

            assert_eq!(
                ctx.named_argument()
                    .map(|a| (a.function.schema.as_deref(), a.function.name.as_str())),
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn identifies_the_arguments_a_call_gives() {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let test_cases = [
            (
                format!("select greet(who => 'x', wh{cursor} => 1)"),
                0,
                vec!["who"],
            ),
            (
                format!("select greet(wh{cursor} => 1, who := 'x')"),
                0,
                vec!["who"],
            ),
            (
                format!("select greet('a', lower('b'), wh{cursor} => 1, loud := true)"),
                2,
                vec!["loud"],
            ),
            (
                format!(r#"select greet("Who" => 'x', wh{cursor} := 1)"#),
                0,
                vec!["Who"],
            ),
            (format!("select greet('a', wh{cursor} := 1)"), 1, vec![]),
            (
                format!("select greet(who => lower(a => 1), wh{cursor} => 1)"),
                0,
                vec!["who"],
            ),
        ];

        for (query, positional, given) in test_cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());
            let ctx = TreesitterContext::new(TreeSitterContextParams {
                position: (position as u32).into(),
                text: text.as_str(),
                tree: &tree,
                server_version_num: None,
            });

            let named = ctx.named_argument().expect(&text);
            assert_eq!(
                (named.positional, named.given.clone()),
                (positional, given.into_iter().map(String::from).collect()),
                "{text}"
            );
        }
    }

    #[test]
    fn does_not_fail_on_leading_whitespace() {
        let cases = vec![
            format!(
                "{}      select * from",
                QueryWithCursorPosition::cursor_marker()
            ),
            format!(
                " {}      select * from",
                QueryWithCursorPosition::cursor_marker()
            ),
        ];

        for query in cases {
            let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

            let tree = get_tree(text.as_str());

            let params = TreeSitterContextParams {
                position: (position as u32).into(),
                text: &text,
                tree: &tree,
                server_version_num: None,
            };

            let ctx = TreesitterContext::new(params);

            let node = &ctx.node_under_cursor;

            assert_eq!(ctx.get_ts_node_content(node), Some("select".into()));

            assert_eq!(
                ctx.wrapping_clause_type,
                Some(crate::context::WrappingClause::Select)
            );
        }
    }

    #[test]
    fn does_not_fail_on_trailing_whitespace() {
        let query = format!(
            "select * from   {}",
            QueryWithCursorPosition::cursor_marker()
        );

        let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

        let tree = get_tree(text.as_str());

        let params = TreeSitterContextParams {
            position: (position as u32).into(),
            text: &text,
            tree: &tree,
            server_version_num: None,
        };

        let ctx = TreesitterContext::new(params);

        let node = &ctx.node_under_cursor;

        assert_eq!(ctx.get_ts_node_content(node), Some("from".into()));
    }

    #[test]
    fn does_not_fail_with_empty_statements() {
        let query = format!("{}", QueryWithCursorPosition::cursor_marker());

        let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

        let tree = get_tree(text.as_str());

        let params = TreeSitterContextParams {
            position: (position as u32).into(),
            text: &text,
            tree: &tree,
            server_version_num: None,
        };

        let ctx = TreesitterContext::new(params);

        let node = &ctx.node_under_cursor;

        assert_eq!(ctx.get_ts_node_content(node), Some("".into()));
        assert_eq!(ctx.wrapping_clause_type, None);
    }

    #[test]
    fn does_not_fail_on_incomplete_keywords() {
        //  Instead of autocompleting "FROM", we'll assume that the user
        // is selecting a certain column name, such as `frozen_account`.
        let query = format!("select * fro{}", QueryWithCursorPosition::cursor_marker());

        let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

        let tree = get_tree(text.as_str());

        let params = TreeSitterContextParams {
            position: (position as u32).into(),
            text: &text,
            tree: &tree,
            server_version_num: None,
        };

        let ctx = TreesitterContext::new(params);

        let node = &ctx.node_under_cursor;

        assert_eq!(ctx.get_ts_node_content(node), Some("fro".into()));
        assert_eq!(ctx.wrapping_clause_type, Some(WrappingClause::Select));
    }

    #[test]
    fn verifies_node_has_field_name() {
        let query = format!(
            r#"create table foo (id int not null, compfoo som{}e_type);"#,
            QueryWithCursorPosition::cursor_marker()
        );
        let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

        let tree = get_tree(text.as_str());

        let params = TreeSitterContextParams {
            position: (position as u32).into(),
            text: &text,
            tree: &tree,
            server_version_num: None,
        };

        let ctx = TreesitterContext::new(params);

        assert!(ctx.node_under_cursor_is_within_field(&["custom_type"]));
    }

    #[test]
    fn does_not_overflow_callstack_on_smaller_treesitter_child() {
        let query = format!(
            r#"select * from persons where id = @i{}d;"#,
            QueryWithCursorPosition::cursor_marker()
        );

        /*
            The query (currently) yields the following treesitter tree for the WHERE clause:

            where [29..43] 'where id = @id'
                keyword_where [29..34] 'where'
                binary_expression [35..43] 'id = @id'
                field [35..37] 'id'
                    any_identifier [35..37] 'id'
                = [38..39] '='
                field [40..43] '@id'
                    any_identifier [40..43] '@id'
                        @ [40..41] '@'

            You can see that the '@' is a child of the "any_identifier" but has a range smaller than its parent's.
            This would crash our context parsing because, at position 42, we weren't at the leaf node but also couldn't
            go to a child on that position.
        */

        let (position, text) = QueryWithCursorPosition::from(query).get_text_and_position();

        let tree = get_tree(text.as_str());

        let params = TreeSitterContextParams {
            position: (position as u32).into(),
            text: &text,
            tree: &tree,
            server_version_num: None,
        };

        // should simply not panic
        let _ = TreesitterContext::new(params);
    }

    #[test]
    fn corrects_the_position_accordingly() {
        let query = "select id, email from some_foo(param1, param2);";
        //           01234567890123456789012345678901234567890123456
        //           0        10        20        30        40

        let tree = get_tree(query);

        struct TestCase {
            cursor_position: u32,
            context_position: usize,
        }

        let cases: Vec<TestCase> = vec![
            TestCase {
                // moves from ',' to 'l' of 'email'
                cursor_position: 9,
                context_position: 8,
            },
            TestCase {
                // stays on 'e' of 'email'
                cursor_position: 11,
                context_position: 11,
            },
            TestCase {
                // moves from '(' to 'o' of 'some_foo'
                cursor_position: 30,
                context_position: 29,
            },
            TestCase {
                // moves from ')' to '2' of 'param2'
                cursor_position: 45,
                context_position: 44,
            },
        ];

        for case in cases {
            let params = TreeSitterContextParams {
                position: case.cursor_position.into(),
                text: query,
                tree: &tree,
                server_version_num: None,
            };

            // should simply not panic
            let ctx = TreesitterContext::new(params);

            assert_eq!(
                ctx.position, case.context_position,
                "received {} but expected {}",
                ctx.position, case.context_position
            );
        }
    }

    #[test]
    fn walks_a_deep_tree_on_a_small_stack() {
        // `a + a + ... + a` nests one level per operator, and the last `a` is the deepest node.
        // The time grows with the square of the depth: 10,000 took a minute on Windows.
        let operands_max = 3_000;
        let query = format!("select {}a from t;", "a + ".repeat(operands_max));
        let last_operand = query.len() - " from t;".len() - 1;

        // Far less stack than a walk with one frame per tree level needs.
        let stack_bytes = 256 * 1024;
        let kind = std::thread::Builder::new()
            .stack_size(stack_bytes)
            .spawn(move || {
                let tree = get_tree(&query);
                let params = TreeSitterContextParams {
                    position: u32::try_from(last_operand)
                        .expect("the query is short")
                        .into(),
                    text: &query,
                    tree: &tree,
                    server_version_num: None,
                };

                TreesitterContext::new(params)
                    .node_under_cursor
                    .kind()
                    .to_owned()
            })
            .expect("spawns the test thread")
            .join()
            .expect("walks the tree without overflowing the stack");

        assert_eq!(kind, "any_identifier");
    }
}
