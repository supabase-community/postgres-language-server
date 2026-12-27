use pgls_catalog::ProcKind;
use pgls_treesitter::{
    context::{TreesitterContext, WrappingClause, WrappingNode},
    goto_node_at_position, goto_previous_leaf, previous_sibling_completed,
};
use std::ops::Range;

use tree_sitter::{InputEdit, Point, Tree};

use super::CompletionRelevanceData;
use crate::providers::helper::word_at_cursor;

/// Parses SQL with `keyword` in place of the bytes in `range`, using incremental parsing.
///
/// Temporarily edits `shared_tree` to hint tree-sitter about the change location,
/// then undoes the edit so the tree can be reused for subsequent keywords.
fn parse_with_replaced_keyword(
    shared_tree: &mut Tree,
    text: &str,
    keyword: &str,
    range: Range<usize>,
) -> Option<Tree> {
    let start_byte = range.start;
    let start_position = point_at(text, start_byte);
    let old_end_byte = range.end;
    let old_end_position = point_at(text, old_end_byte);

    let new_end_byte = start_byte + keyword.len();
    let new_end_position = Point {
        row: start_position.row,
        column: start_position.column + keyword.len(),
    };

    shared_tree.edit(&InputEdit {
        new_end_byte,
        new_end_position,
        old_end_byte,
        old_end_position,
        start_byte,
        start_position,
    });

    let mut parser = tree_sitter::Parser::new();

    let replaced_sql = format!(
        "{}{}{}",
        &text[..start_byte],
        keyword,
        &text[old_end_byte..]
    );

    // No tree means a cancelled parse; the edit is undone either way.
    let tree = parser
        .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
        .ok()
        .and_then(|()| parser.parse(replaced_sql, Some(shared_tree)));

    // undo edit so shared_tree can be reused
    shared_tree.edit(&InputEdit {
        new_end_byte: old_end_byte,
        new_end_position: old_end_position,
        old_end_byte: new_end_byte,
        old_end_position: new_end_position,
        start_byte,
        start_position,
    });

    tree
}

/// The row and the byte column of `byte` in `text`. Rows end at `\n` only, as in tree-sitter.
fn point_at(text: &str, byte: usize) -> Point {
    let before = text.as_bytes().get(..byte).unwrap_or_default();
    let line_start = before
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);

    Point {
        row: before.iter().filter(|b| **b == b'\n').count(),
        column: byte - line_start,
    }
}

#[derive(Debug)]
pub(crate) struct CompletionFilter<'a> {
    data: CompletionRelevanceData<'a>,
}

impl<'a> From<CompletionRelevanceData<'a>> for CompletionFilter<'a> {
    fn from(value: CompletionRelevanceData<'a>) -> Self {
        Self { data: value }
    }
}

impl CompletionFilter<'_> {
    pub(crate) fn is_relevant(
        &self,
        ctx: &TreesitterContext,
        shared_tree: &mut Tree,
    ) -> Option<()> {
        if let CompletionRelevanceData::Keyword(kw) = self.data {
            self.check_keyword_requires_prefix(ctx, kw)?;
            self.valid_keyword(ctx, shared_tree)?;
            Some(())
        } else if let CompletionRelevanceData::NamedArgument(_)
        | CompletionRelevanceData::PlpgsqlKeyword(_)
        | CompletionRelevanceData::Type(_) = self.data
        {
            // Only offered on the name of a named argument, at the start of a statement of a
            // PL/pgSQL body and at the type of a declaration.
            Some(())
        } else {
            self.completable_context(ctx)?;

            self.check_specific_node_type(ctx)
                // we want to rely on treesitter more, so checking the clause is a fallback
                .or_else(|| self.check_clause(ctx))?;

            self.check_invocation(ctx)?;
            self.check_call_target(ctx)?;
            self.check_mentioned_schema_or_alias(ctx)?;
            self.check_column_in_scope(ctx)?;
            self.check_sort_clause(ctx)?;
            self.check_merge_visibility(ctx)?;

            Some(())
        }
    }

    fn completable_context(&self, ctx: &TreesitterContext) -> Option<()> {
        if ctx.wrapping_node_kind.is_none() && ctx.wrapping_clause_type.is_none() {
            return None;
        }

        let current_node_kind = ctx.node_under_cursor.kind();

        if current_node_kind.starts_with("keyword_")
            || current_node_kind == "="
            || current_node_kind == ","
            || current_node_kind == "ERROR"
        {
            return None;
        }

        if ctx.before_cursor_matches_kind(&["ERROR"]) {
            return None;
        }

        // "literal" nodes can be identfiers wrapped in quotes:
        // `select "email" from auth.users;`
        // Here, "email" is a literal node.
        if current_node_kind == "literal" {
            match self.data {
                CompletionRelevanceData::Column(_) => match ctx.wrapping_clause_type.as_ref() {
                    Some(WrappingClause::Select)
                    | Some(WrappingClause::Where)
                    | Some(WrappingClause::Join { .. })
                    | Some(WrappingClause::Update)
                    | Some(WrappingClause::Delete)
                    | Some(WrappingClause::Returning)
                    | Some(WrappingClause::Merge)
                    | Some(WrappingClause::MergeWhen)
                    | Some(WrappingClause::Insert)
                    | Some(WrappingClause::OrderBy | WrappingClause::GroupBy)
                    | Some(WrappingClause::DropColumn)
                    | Some(WrappingClause::AlterColumn)
                    | Some(WrappingClause::RenameColumn) => {
                        // the literal is probably a column
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }

        if ctx.node_under_cursor.kind() == "any_identifier"
            && (ctx.history_ends_with(&["alias", "any_identifier"])
                // `o` in `returning with (old as o)` is a new name too.
                || ctx.history_ends_with(&["returning_with_item", "any_identifier"]))
        {
            return None;
        }

        // The column aliases of a FROM item, `a` in `from f() as v(a)`, are new names too.
        if ctx.history_ends_with(&["relation", "list", "column", "column_identifier"]) {
            return None;
        }

        // A type name, as in `x::i` or `create table t (a i`, is neither a column nor a function.
        if ctx.node_under_cursor_is_within_field(&["custom_type"])
            && matches!(
                self.data,
                CompletionRelevanceData::Column(_)
                    | CompletionRelevanceData::Function(_)
                    | CompletionRelevanceData::Parameter { .. }
                    | CompletionRelevanceData::Variable(_)
            )
        {
            return None;
        }

        // A column that can't be qualified, like the target of `SET col = ...`, is a name and
        // not a value.
        if current_node_kind == "column_identifier"
            && matches!(
                self.data,
                CompletionRelevanceData::Parameter { .. } | CompletionRelevanceData::Variable(_)
            )
        {
            return None;
        }

        // No autocompletions if there are two identifiers without a separator.
        if ctx.node_under_cursor_prev_sibling_kind().is_some_and(|p| {
            (p == "any_identifier" || p == "object_reference")
                && ctx.node_under_cursor.kind() == "any_identifier"
        }) {
            return None;
        }

        // no completions if we're right after an asterisk:
        // `select * {}`
        if ctx
            .node_under_cursor_prev_sibling_kind()
            .is_some_and(|p| p == "all_fields" && ctx.node_under_cursor.kind() == "any_identifier")
        {
            return None;
        }

        Some(())
    }

    fn check_specific_node_type(&self, ctx: &TreesitterContext) -> Option<()> {
        let kind = ctx.node_under_cursor.kind();

        let is_allowed = match kind {
            "column_identifier" => matches!(self.data, CompletionRelevanceData::Column(_)),
            "role_identifier" => matches!(self.data, CompletionRelevanceData::Role(_)),
            "function_identifier" => matches!(self.data, CompletionRelevanceData::Function(_)),
            "schema_identifier" => matches!(self.data, CompletionRelevanceData::Schema(_)),
            "table_identifier" => matches!(self.data, CompletionRelevanceData::Table(_)),
            "policy_identifier" => matches!(self.data, CompletionRelevanceData::Policy(_)),

            "any_identifier" => match self.data {
                CompletionRelevanceData::Column(_)
                | CompletionRelevanceData::Parameter { .. }
                | CompletionRelevanceData::Variable(_) => {
                    let matches_field = ctx.node_under_cursor_is_within_field(&[
                        "object_reference_1of1",
                        "object_reference_2of2",
                        "object_reference_3of3",
                        "column_reference_1of1",
                        "column_reference_2of2",
                        "column_reference_3of3",
                    ]);

                    let has_any_qualifier = ctx.has_any_qualifier();

                    matches_field || has_any_qualifier
                }

                CompletionRelevanceData::Schema(_) => ctx.node_under_cursor_is_within_field(&[
                    "object_reference_1of1",
                    "object_reference_1of2",
                    "object_reference_1of3",
                    "type_reference_1of1",
                    "table_reference_1of1",
                    "column_reference_1of1",
                    "column_reference_1of2",
                    "function_reference_1of1",
                ]),

                CompletionRelevanceData::Function(f) => {
                    ctx.node_under_cursor_is_within_field(&[
                        "object_reference_1of1",
                        "object_reference_2of2",
                        "function_reference_1of1",
                    ]) && !(ctx.history_ends_with(&[
                        "check_or_using_clause",
                        "binary_expression",
                        "object_reference",
                        "any_identifier",
                    ]) && matches!(f.kind, ProcKind::Aggregate))
                }

                CompletionRelevanceData::Table(_) => {
                    ctx.node_under_cursor_is_within_field(&[
                        "object_reference_1of1",
                        "object_reference_1of2",
                        "object_reference_2of2",
                        "object_reference_2of3",
                        "table_reference_1of1",
                        "column_reference_1of1",
                        "column_reference_1of2",
                        "column_reference_2of2",
                    ]) && !ctx.history_ends_with(&[
                        "update",
                        "assignment",
                        "column_reference",
                        "any_identifier",
                    ])
                }
                _ => false,
            },

            _ => false,
        };

        if is_allowed { Some(()) } else { None }
    }

    fn check_clause(&self, ctx: &TreesitterContext) -> Option<()> {
        ctx.wrapping_clause_type
            .as_ref()
            .map(|clause| {
                match self.data {
                    CompletionRelevanceData::Table(_) => match clause {
                        WrappingClause::From => true,

                        WrappingClause::Update => ctx
                            .wrapping_node_kind
                            .as_ref()
                            .is_none_or(|n| n != &WrappingNode::Assignment),

                        WrappingClause::RevokeStatement | WrappingClause::GrantStatement => ctx
                            .history_ends_with(&[
                                "grantable_on_table",
                                "object_reference",
                                "any_identifier",
                            ]),

                        WrappingClause::Join { on_node: None } => true,
                        WrappingClause::Join { on_node: Some(on) } => {
                            ctx.node_under_cursor.start_byte() < on.end_byte()
                        }

                        WrappingClause::Insert => {
                            ctx.wrapping_node_kind
                                .as_ref()
                                .is_none_or(|n| n != &WrappingNode::List)
                                && (ctx.before_cursor_matches_kind(&["keyword_into"])
                                    || (ctx.before_cursor_matches_kind(&["."])
                                        && ctx.history_ends_with(&[
                                            "object_reference",
                                            "any_identifier",
                                        ])))
                        }

                        WrappingClause::DropTable | WrappingClause::AlterTable => ctx
                            .before_cursor_matches_kind(&[
                                "keyword_exists",
                                "keyword_only",
                                "keyword_table",
                            ]),

                        WrappingClause::Merge => is_merge_relation(ctx),

                        WrappingClause::CreatePolicy
                        | WrappingClause::AlterPolicy
                        | WrappingClause::DropPolicy => {
                            ctx.history_ends_with(&["object_reference", "any_identifier"])
                                && ctx.before_cursor_matches_kind(&["keyword_on", "."])
                        }

                        _ => false,
                    },

                    CompletionRelevanceData::Column(_) => {
                        match clause {
                            WrappingClause::Select
                            | WrappingClause::Update
                            | WrappingClause::Delete
                            | WrappingClause::Returning
                            | WrappingClause::MergeWhen
                            | WrappingClause::OrderBy
                            | WrappingClause::GroupBy
                            | WrappingClause::DropColumn => true,

                            // The join condition.
                            WrappingClause::Merge => !is_merge_relation(ctx),

                            WrappingClause::RenameColumn => ctx
                                .before_cursor_matches_kind(&["keyword_rename", "keyword_column"]),

                            WrappingClause::AlterColumn => {
                                ctx.before_cursor_matches_kind(&["keyword_alter", "keyword_column"])
                            }

                            // We can complete columns in JOIN cluases, but only if we are after the
                            // ON node in the "ON u.id = posts.user_id" part.
                            WrappingClause::Join { on_node: Some(on) } => {
                                ctx.node_under_cursor.start_byte() >= on.end_byte()
                            }

                            // we are in a JOIN, but definitely not after an ON
                            WrappingClause::Join { on_node: None } => false,

                            WrappingClause::Insert => ctx
                                .wrapping_node_kind
                                .as_ref()
                                .is_some_and(|n| n == &WrappingNode::List),

                            // only autocomplete left side of binary expression, and the
                            // arguments of a call
                            WrappingClause::Where => {
                                ctx.before_cursor_matches_kind(&["keyword_and", "keyword_where"])
                                    || ctx.node_under_cursor_is_within_field(&["parameter"])
                            }

                            WrappingClause::CheckOrUsingClause => {
                                ctx.before_cursor_matches_kind(&["(", "keyword_and"])
                                    || ctx.wrapping_node_kind.as_ref().is_some_and(|nk| {
                                        matches!(nk, WrappingNode::BinaryExpression)
                                    })
                            }

                            _ => false,
                        }
                    }

                    // A value, wherever a column is one, and on both sides of a condition.
                    CompletionRelevanceData::Parameter { .. }
                    | CompletionRelevanceData::Variable(_) => match clause {
                        WrappingClause::Select
                        | WrappingClause::Update
                        | WrappingClause::Delete
                        | WrappingClause::Returning
                        | WrappingClause::MergeWhen
                        | WrappingClause::OrderBy
                        | WrappingClause::GroupBy
                        | WrappingClause::Where => true,

                        WrappingClause::Merge => !is_merge_relation(ctx),

                        WrappingClause::Join { on_node: Some(on) } => {
                            ctx.node_under_cursor.start_byte() >= on.end_byte()
                        }

                        _ => false,
                    },

                    CompletionRelevanceData::Function(f) => match clause {
                        // DELETE takes a table, not a function.
                        WrappingClause::From => !ctx.history_ends_with(&[
                            "delete_statement",
                            "from",
                            "table_reference",
                            "any_identifier",
                        ]),

                        WrappingClause::Select
                        | WrappingClause::Returning
                        | WrappingClause::MergeWhen
                        | WrappingClause::Where
                        | WrappingClause::OrderBy
                        | WrappingClause::GroupBy
                        | WrappingClause::Join { .. } => true,

                        WrappingClause::Merge => !is_merge_relation(ctx),

                        WrappingClause::CheckOrUsingClause => {
                            !matches!(f.kind, ProcKind::Aggregate)
                                && (ctx.before_cursor_matches_kind(&["(", "keyword_and"])
                                    || ctx.wrapping_node_kind.as_ref().is_some_and(|nk| {
                                        matches!(nk, WrappingNode::BinaryExpression)
                                    }))
                        }

                        _ => false,
                    },

                    CompletionRelevanceData::Schema(_) => match clause {
                        WrappingClause::Select
                        | WrappingClause::Returning
                        | WrappingClause::MergeWhen
                        | WrappingClause::Merge
                        | WrappingClause::Join { .. }
                        | WrappingClause::Update
                        | WrappingClause::Delete => true,

                        WrappingClause::RevokeStatement | WrappingClause::GrantStatement => {
                            (ctx.history_ends_with(&[
                                "grantable_on_table",
                                "object_reference",
                                "any_identifier",
                            ]) && !ctx.has_any_qualifier())
                                || ctx.history_ends_with(&["grantable_on_all", "any_identifier"])
                        }

                        WrappingClause::Where => {
                            ctx.before_cursor_matches_kind(&["keyword_and", "keyword_where"])
                        }

                        WrappingClause::DropTable | WrappingClause::AlterTable => ctx
                            .before_cursor_matches_kind(&[
                                "keyword_exists",
                                "keyword_only",
                                "keyword_table",
                            ]),

                        WrappingClause::Insert => {
                            ctx.wrapping_node_kind
                                .as_ref()
                                .is_none_or(|n| n != &WrappingNode::List)
                                && ctx.before_cursor_matches_kind(&["keyword_into"])
                        }

                        WrappingClause::CreatePolicy
                        | WrappingClause::AlterPolicy
                        | WrappingClause::DropPolicy => {
                            ctx.before_cursor_matches_kind(&["keyword_on"])
                        }

                        _ => false,
                    },

                    CompletionRelevanceData::Policy(_) => {
                        matches!(
                            clause,
                            // not CREATE – there can't be existing policies.
                            WrappingClause::AlterPolicy | WrappingClause::DropPolicy
                        ) && ctx.before_cursor_matches_kind(&["keyword_policy", "keyword_exists"])
                    }

                    CompletionRelevanceData::Role(_) => match clause {
                        WrappingClause::DropRole | WrappingClause::AlterRole => true,

                        WrappingClause::SetStatement => ctx
                            .before_cursor_matches_kind(&["keyword_role", "keyword_authorization"]),

                        WrappingClause::RevokeStatement | WrappingClause::GrantStatement => {
                            ctx.history_ends_with(&["role_specification", "any_identifier"])
                                || (ctx.node_under_cursor.kind() == "any_identifier"
                                    && ctx.before_cursor_matches_kind(&[
                                        "keyword_grant",
                                        "keyword_revoke",
                                        "keyword_for",
                                    ]))
                        }

                        WrappingClause::AlterPolicy | WrappingClause::CreatePolicy => {
                            ctx.before_cursor_matches_kind(&["keyword_to"])
                                && ctx.history_ends_with(&["policy_to_role", "any_identifier"])
                        }

                        _ => false,
                    },

                    CompletionRelevanceData::NamedArgument(_)
                    | CompletionRelevanceData::Keyword(_)
                    | CompletionRelevanceData::PlpgsqlKeyword(_)
                    | CompletionRelevanceData::Type(_) => true,
                }
            })
            .and_then(|is_ok| if is_ok { Some(()) } else { None })
    }

    /// Once the statement names its relations, an unqualified column can only come from one of
    /// them, so the columns of every other table aren't offered: `select * from orders where st|`
    /// offers `status`, not the `stattarget` of `pg_attribute`. Before the statement names one,
    /// as in `select |`, every column is. A relation of an outer query counts, for correlated
    /// subqueries. A field of a composite value, as in `(new).|`, is qualified by the value and
    /// left to the other checks.
    fn check_column_in_scope(&self, ctx: &TreesitterContext) -> Option<()> {
        let CompletionRelevanceData::Column(column) = self.data else {
            return Some(());
        };
        if matches!(
            ctx.wrapping_clause_type,
            Some(WrappingClause::OrderBy | WrappingClause::GroupBy)
        ) {
            // FROM is before these clauses, so the relations are known. An output column has no
            // relation.
            return (ctx.has_any_qualifier()
                || column.table_name.is_empty()
                || ctx.is_sorted_relation(&column.schema_name, &column.table_name))
            .then_some(());
        }

        let scoped_clause = matches!(
            ctx.wrapping_clause_type,
            Some(
                WrappingClause::Select
                    | WrappingClause::Where
                    | WrappingClause::Join { .. }
                    | WrappingClause::Update
                    | WrappingClause::Delete
                    | WrappingClause::Returning
            )
        );
        if !scoped_clause
            || ctx.has_any_qualifier()
            || ctx.before_cursor_matches_kind(&["."])
            || !ctx.has_any_mentioned_relations()
        {
            return Some(());
        }

        let mentioned_in = |schema: Option<String>| {
            ctx.get_mentioned_relations(&schema)
                .is_some_and(|relations| relations.contains(&column.table_name))
        };
        (mentioned_in(None) || mentioned_in(Some(column.schema_name.clone()))).then_some(())
    }

    /// ORDER BY of a set operation takes only its output columns, and GROUP BY no aggregates and
    /// window functions. In both, only the relations of FROM qualify a column. Like Postgres' [`transformSetOperationStmt`] and [`check_agglevels_and_constraints`].
    ///
    /// [`transformSetOperationStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L1751
    /// [`check_agglevels_and_constraints`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_agg.c#L307
    fn check_sort_clause(&self, ctx: &TreesitterContext) -> Option<()> {
        if ctx.sorts_set_operation() {
            return matches!(
                self.data,
                CompletionRelevanceData::Column(column) if column.table_name.is_empty()
            )
            .then_some(());
        }
        let is_grouped = match ctx.wrapping_clause_type {
            Some(WrappingClause::GroupBy) => true,
            Some(WrappingClause::OrderBy) => false,
            _ => return Some(()),
        };
        // The type of a cast.
        if ctx.node_under_cursor_is_within_field(&["custom_type"]) {
            return None;
        }
        let is_allowed = match self.data {
            CompletionRelevanceData::Function(f) => match f.kind {
                ProcKind::Aggregate | ProcKind::Window => !is_grouped,
                ProcKind::Procedure => false,
                _ => true,
            },
            // The qualifier of a column.
            CompletionRelevanceData::Table(table) => {
                ctx.is_sorted_relation(&table.schema, &table.name)
            }
            _ => true,
        };
        is_allowed.then_some(())
    }

    /// A `WHEN` clause of MERGE sees only the target, only the source, or both.
    fn check_merge_visibility(&self, ctx: &TreesitterContext) -> Option<()> {
        let hidden = match self.data {
            CompletionRelevanceData::Column(column) => {
                ctx.is_hidden_merge_relation(&column.schema_name, &column.table_name)
            }
            CompletionRelevanceData::Table(table) => {
                ctx.is_hidden_merge_relation(&table.schema, &table.name)
            }
            _ => false,
        };
        (!hidden).then_some(())
    }

    /// `CALL` takes a procedure, and its arguments take functions: Postgres rejects `CALL` of a
    /// function and a procedure in an expression.
    fn check_call_target(&self, ctx: &TreesitterContext) -> Option<()> {
        let CompletionRelevanceData::Function(f) = self.data else {
            return Some(());
        };

        if ctx.wrapping_clause_type != Some(WrappingClause::Call) {
            return Some(());
        }

        let is_target = !ctx.node_under_cursor_is_within_field(&["parameter"]);
        (is_target == matches!(f.kind, ProcKind::Procedure)).then_some(())
    }

    /// The name of a call, as in `upp|er(name)`, is a function and not a value. The name of a
    /// named argument, as in `greet(wh| => name)`, is a parameter of the function and neither.
    /// The grammar has no named arguments, so the `=>` or `:=` after the word tells them apart.
    fn check_invocation(&self, ctx: &TreesitterContext) -> Option<()> {
        if ctx.named_argument().is_some() {
            return None;
        }
        // Not a named argument, as in `greet((wh| => name))`, but no value either.
        if ctx.node_under_cursor_is_within_field(&["parameter"]) {
            let after_word = ctx.text[word_at_cursor(ctx).end..].trim_start();
            if after_word.starts_with("=>") || after_word.starts_with(":=") {
                return None;
            }
        }

        if !ctx.is_invocation {
            return Some(());
        }

        match self.data {
            CompletionRelevanceData::Table(_)
            | CompletionRelevanceData::Column(_)
            | CompletionRelevanceData::Parameter { .. }
            | CompletionRelevanceData::Variable(_) => return None,
            _ => {}
        }

        Some(())
    }

    fn check_mentioned_schema_or_alias(&self, ctx: &TreesitterContext) -> Option<()> {
        let tail_qualifier = match ctx.tail_qualifier_sanitized() {
            Some(q) => q,
            None => return Some(()), // no qualifier = this check passes
        };

        let matches = match self.data {
            CompletionRelevanceData::Table(table) => table.schema == tail_qualifier,
            CompletionRelevanceData::Function(f) => f.schema == tail_qualifier,
            CompletionRelevanceData::Column(col) => {
                let table = ctx
                    .get_mentioned_table_for_alias(&tail_qualifier)
                    .unwrap_or(&tail_qualifier);

                col.table_name == table.as_str()
                    && ctx
                        .head_qualifier_sanitized()
                        .is_none_or(|schema| col.schema_name == schema.as_str())
            }

            // `fn.param`, qualified with the name of the function.
            CompletionRelevanceData::Parameter { function, .. } => {
                function.function_name == tail_qualifier && ctx.head_qualifier_sanitized().is_none()
            }

            // `label.variable`: the provider only offers the variables of the blocks with the
            // label.
            CompletionRelevanceData::Variable(_) => ctx.head_qualifier_sanitized().is_none(),

            // we should never allow schema suggestions if there already was one.
            CompletionRelevanceData::Schema(_) => false,
            // no policy or row completion if user typed a schema node first.
            CompletionRelevanceData::Policy(_) | CompletionRelevanceData::Role(_) => false,
            CompletionRelevanceData::NamedArgument(_)
            | CompletionRelevanceData::Keyword(_)
            | CompletionRelevanceData::PlpgsqlKeyword(_)
            | CompletionRelevanceData::Type(_) => false,
        };

        if !matches {
            return None;
        }

        Some(())
    }

    /// Filters out keywords marked with `require_prefix` unless the user has started typing them.
    ///
    /// Some keywords like `and`, `as`, `like` are too noisy to show unprompted since they'd
    /// appear in nearly every completion list. We only suggest them once the user types at
    /// least the first character.
    fn check_keyword_requires_prefix(
        &self,
        ctx: &TreesitterContext,
        kw: &crate::providers::SqlKeyword,
    ) -> Option<()> {
        if !kw.require_prefix {
            return Some(());
        }

        // After `WHEN [NOT] MATCHED [BY SOURCE | TARGET]` of MERGE, only `AND` and `THEN`
        // continue the clause.
        if goto_previous_leaf(ctx.node_under_cursor).is_some_and(|leaf| {
            matches!(
                leaf.kind(),
                "keyword_matched" | "keyword_source" | "keyword_target"
            ) && leaf
                .parent()
                .is_some_and(|clause| clause.kind() == "when_clause")
        }) {
            return Some(());
        }

        let content = &ctx.text[word_at_cursor(ctx)];
        if content.is_empty() || crate::sanitization::is_sanitized_token(content) {
            return None;
        }

        let first = content.chars().next()?;
        if !kw.name.starts_with(first.to_ascii_lowercase()) {
            return None;
        }

        Some(())
    }

    /// Validates whether a keyword would produce valid SQL at the current cursor position.
    ///
    /// Uses speculative parsing: injects the keyword into the SQL text at the cursor position,
    /// re-parses, and checks if the result is grammatically valid. The `shared_tree` is
    /// temporarily edited to enable tree-sitter's incremental parsing optimization.
    ///
    /// # Validation rules
    ///
    /// 1. **Parse error** → reject. The keyword produces invalid SQL.
    ///
    /// 2. **Error recovery** → accept. If the previous clause was an ERROR node and injecting
    ///    the keyword fixes it, the keyword helped tree-sitter recover.
    ///
    /// 3. **Statement boundary** → only accept `starts_statement` keywords (like `SELECT`,
    ///    `INSERT`) when there's no current clause or we're after a semicolon.
    ///
    /// 4. **Clause completion check** → the core logic. Replacing/inserting a keyword is valid
    ///    only if it doesn't
    ///      - make a current finished clause unfinished
    ///      - fully replaces the previous unfinished clause
    ///
    ///    See `GRAMMAR_GUIDELINES.md` for how `@end` field markers track clause completion.
    fn valid_keyword(&self, ctx: &TreesitterContext, shared_tree: &mut Tree) -> Option<()> {
        let keyword = if let CompletionRelevanceData::Keyword(kw) = self.data {
            kw
        } else {
            return Some(());
        };

        let word = word_at_cursor(ctx);
        let start_byte = word.start;
        let tree = parse_with_replaced_keyword(shared_tree, ctx.text, keyword.name, word)?;

        if tree.root_node().has_error() {
            return None;
        }

        // The grammar reads some keywords as names in some places, like `usage` in
        // `grant usage to bob`. There, the keyword is a name and no keyword completion.
        if goto_node_at_position(&tree, start_byte)
            .is_some_and(|node| !node.kind().starts_with("keyword_"))
        {
            return None;
        }

        if ctx.previous_clause.is_some_and(|n| n.kind() == "ERROR") {
            return Some(());
        }

        let clause_to_investigate = if ctx.node_under_cursor.kind() != "ERROR" {
            ctx.current_clause
        } else {
            ctx.previous_clause
        };

        if clause_to_investigate.is_none() || ctx.previous_clause.is_some_and(|n| n.kind() == ";") {
            if keyword.starts_statement {
                return Some(());
            } else {
                return None;
            }
        }

        // The grammar can't read the word at the cursor, like the sanitized token after a column
        // type, so the clauses around it are an ERROR and say nothing. The keyword fits if
        // every clause before it is finished in the tree with the keyword.
        if ctx.node_under_cursor.kind() == "ERROR"
            || ctx.current_clause.is_some_and(|n| n.kind() == "ERROR")
        {
            let mut node = goto_node_at_position(&tree, start_byte);
            while let Some(investigated) = node {
                if !previous_sibling_completed(investigated) {
                    return None;
                }
                node = investigated.parent();
            }
            return Some(());
        }

        if let Some(investigated_node) = goto_node_at_position(&tree, start_byte) {
            if !previous_sibling_completed(investigated_node) {
                return None;
            }

            let old_unfinished_parent = clause_to_investigate?;

            let mut new_parent = investigated_node.parent();

            while let Some(parent) = new_parent {
                if !previous_sibling_completed(parent) {
                    return None;
                }

                if parent.kind() == old_unfinished_parent.kind()
                    || parent.start_byte() < old_unfinished_parent.start_byte()
                {
                    break;
                }

                new_parent = parent.parent();
            }

            if let Some(new_parent) = new_parent {
                if new_parent.kind() != old_unfinished_parent.kind() {
                    return None;
                }

                if new_parent.start_byte() != old_unfinished_parent.start_byte() {
                    return None;
                }

                return Some(());
            }
        }

        None
    }
}

/// Whether the cursor is on the target or the source of MERGE, rather than in its join condition.
fn is_merge_relation(ctx: &TreesitterContext) -> bool {
    ctx.before_cursor_matches_kind(&["keyword_into", "keyword_using"])
}

#[cfg(test)]
mod tests {
    use sqlx::{Executor, PgPool};

    use crate::test_helper::{
        CompletionAssertion, assert_complete_results, assert_no_complete_results,
    };

    use pgls_test_utils::QueryWithCursorPosition;

    #[pgls_test_utils::db_test]
    async fn completion_after_asterisk(pool: PgPool) {
        let setup = r#"
            create table users (
                id serial primary key,
                email text,
                address text
            );
        "#;

        pool.execute(setup).await.unwrap();

        assert_complete_results(
            format!("select * {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![
                CompletionAssertion::LabelAndKind(
                    "except".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind("for".into(), crate::CompletionItemKind::Keyword),
                CompletionAssertion::LabelAndKind(
                    "from".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "group".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "intersect".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "limit".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "offset".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "order".into(),
                    crate::CompletionItemKind::Keyword,
                ),
                CompletionAssertion::LabelAndKind(
                    "union".into(),
                    crate::CompletionItemKind::Keyword,
                ),
            ],
            None,
            &pool,
        )
        .await;

        // if there s a COMMA after the asterisk, we're good
        assert_complete_results(
            format!("select *, {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            vec![
                CompletionAssertion::Label("address".into()),
                CompletionAssertion::Label("email".into()),
                CompletionAssertion::Label("id".into()),
            ],
            None,
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn completion_after_create_table(pool: PgPool) {
        assert_no_complete_results(
            format!("create table {}", QueryWithCursorPosition::cursor_marker()).as_str(),
            None,
            &pool,
        )
        .await;
    }

    #[pgls_test_utils::db_test]
    async fn completion_in_column_definitions(pool: PgPool) {
        let query = format!(
            r#"create table instruments ( {} )"#,
            QueryWithCursorPosition::cursor_marker()
        );
        assert_no_complete_results(query.as_str(), None, &pool).await;
    }

    /// A call's arguments are values: the columns of the statement's relations and functions, in
    /// calls nested in calls and after the `=>` of a named argument. The name of the function
    /// and of a named argument aren't values.
    #[pgls_test_utils::db_test]
    async fn completes_values_in_call_arguments(pool: PgPool) {
        let setup = r#"
            create table users (id int, name text);
            create function greet(who text, loud bool default false) returns text
              language sql as 'select who';
        "#;
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for query in [
            format!("select length(n{cursor}) from users"),
            format!("select upper(lower(n{cursor})) from users"),
            format!("select greet(id::text, n{cursor}) from users"),
            format!("select greet(who => n{cursor}) from users"),
            format!("select * from users where length(n{cursor}) > 1"),
        ] {
            assert_complete_results(
                &query,
                vec![CompletionAssertion::LabelAndKind(
                    "name".into(),
                    crate::CompletionItemKind::Column,
                )],
                None,
                &pool,
            )
            .await;
        }

        // A function in an argument is a call of its own.
        assert_complete_results(
            &format!("select length(gree{cursor}) from users"),
            vec![CompletionAssertion::CompletionTextAndRange(
                "greet(${1:who}, ${2:loud})".into(),
                pgls_text_size::TextRange::new(14.into(), 18.into()),
            )],
            None,
            &pool,
        )
        .await;
        for query in [
            format!("select * from users where length(gree{cursor}) > 1"),
            format!("call greet(gree{cursor})"),
        ] {
            assert_complete_results(
                &query,
                vec![CompletionAssertion::LabelAndKind(
                    "greet".into(),
                    crate::CompletionItemKind::Function,
                )],
                None,
                &pool,
            )
            .await;
        }

        for query in [
            format!("select gree{cursor}(name) from users"),
            format!("select greet(wh{cursor} => name) from users"),
        ] {
            assert_complete_results(
                &query,
                vec![CompletionAssertion::KindNotExists(
                    crate::CompletionItemKind::Column,
                )],
                None,
                &pool,
            )
            .await;
        }
        assert_complete_results(
            &format!("select greet(wh{cursor} => name) from users"),
            vec![CompletionAssertion::KindNotExists(
                crate::CompletionItemKind::Function,
            )],
            None,
            &pool,
        )
        .await;
    }

    /// A value right before a cast or an operator, in a call or not.
    #[pgls_test_utils::db_test]
    async fn completes_values_before_a_cast(pool: PgPool) {
        pool.execute("create table users (id int, name text);")
            .await
            .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for query in [
            format!("select n{cursor}::text from users"),
            format!("select lower(n{cursor}::text) from users"),
            format!("select * from users where n{cursor}::text = 'x'"),
            format!("select * from users where n{cursor}= 'x'"),
        ] {
            assert_complete_results(
                &query,
                vec![CompletionAssertion::LabelAndKind(
                    "name".into(),
                    crate::CompletionItemKind::Column,
                )],
                None,
                &pool,
            )
            .await;
        }
    }

    /// Spots where Postgres rejects what was offered there, from the completion harness.
    #[pgls_test_utils::db_test]
    async fn no_items_that_postgres_rejects(pool: PgPool) {
        let setup = r#"
            create table users (id int, name text);
            create function user_count() returns bigint language sql as 'select 1';
        "#;
        pool.execute(setup).await.unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        // The column aliases of a FROM item are new names.
        for query in [
            format!("select * from (values (1)) v({cursor}"),
            format!("select * from users as u(i{cursor}"),
            format!("select * from user_count() as c(a, {cursor}"),
        ] {
            assert_no_complete_results(&query, None, &pool).await;
        }

        // A type name is neither a column nor a function.
        for query in [
            format!("select id::u{cursor} from users"),
            format!("create table t (a u{cursor}"),
        ] {
            assert_complete_results(
                &query,
                vec![
                    CompletionAssertion::KindNotExists(crate::CompletionItemKind::Column),
                    CompletionAssertion::KindNotExists(crate::CompletionItemKind::Function),
                ],
                None,
                &pool,
            )
            .await;
        }

        // DELETE takes a table.
        assert_complete_results(
            &format!("delete from u{cursor}"),
            vec![
                CompletionAssertion::LabelAndKind("users".into(), crate::CompletionItemKind::Table),
                CompletionAssertion::KindNotExists(crate::CompletionItemKind::Function),
            ],
            None,
            &pool,
        )
        .await;

        // Postgres has no `CREATE EXTERNAL TABLE`.
        assert_complete_results(
            &format!("create t{cursor}"),
            vec![CompletionAssertion::LabelNotExists("external".into())],
            None,
            &pool,
        )
        .await;

        // ALTER TABLE adds a column only after ADD.
        for query in [
            format!("alter table users detach p{cursor}"),
            format!("alter table users disable tri{cursor}"),
        ] {
            assert_complete_results(
                &query,
                vec![
                    CompletionAssertion::KindNotExists(crate::CompletionItemKind::Column),
                    CompletionAssertion::KindNotExists(crate::CompletionItemKind::Function),
                ],
                None,
                &pool,
            )
            .await;
        }
    }
}
