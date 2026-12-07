use crate::NodeEnum;
use crate::protobuf::{IntoClause, Node, SelectStmt, SetOperation};

/// How many arms of a chain of set operations, like `select 1 union select 2 union ...`, are
/// followed to the left-most select. Postgres transforms the chain recursively, and fails with
/// its stack depth limit long before a hundred thousand arms.
const SET_OPERATION_ARMS_MAX: usize = 100_000;

impl SelectStmt {
    /// The left-most select of a chain of set operations, whose columns name those of the chain
    /// and which holds its `INTO`, or the select itself. `None` after [`SET_OPERATION_ARMS_MAX`]
    /// arms.
    pub fn leftmost(&self) -> Option<&SelectStmt> {
        let mut select = self;
        for _ in 0..SET_OPERATION_ARMS_MAX {
            if select.op() == SetOperation::SetopNone {
                return Some(select);
            }
            select = select.larg.as_deref()?;
        }
        tracing::warn!(
            "stopped looking for the left-most select after {SET_OPERATION_ARMS_MAX} set operations"
        );
        None
    }

    /// The `INTO` of `SELECT ... INTO`, which makes the statement create a table. In a set
    /// operation like `select 1 into t union select 2`, it is on the left-most select
    /// ([`transformOptionalSelectInto`]), not in the [`SelectStmt::into_clause`] of the statement.
    ///
    /// [`transformOptionalSelectInto`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L273
    pub fn into_clause_of_query(&self) -> Option<&IntoClause> {
        self.leftmost()?.into_clause.as_deref()
    }

    /// The values of a `SELECT` that has nothing but a select list without names, like the
    /// `SELECT x > 0` that Postgres parses a PL/pgSQL expression as. `None` for any other
    /// `SELECT`.
    pub fn select_list_values(&self) -> Option<Vec<&Node>> {
        let only_a_select_list = self.op() == SetOperation::SetopNone
            && self.distinct_clause.is_empty()
            && self.into_clause.is_none()
            && self.from_clause.is_empty()
            && self.where_clause.is_none()
            && self.group_clause.is_empty()
            && self.having_clause.is_none()
            && self.window_clause.is_empty()
            && self.values_lists.is_empty()
            && self.sort_clause.is_empty()
            && self.limit_offset.is_none()
            && self.limit_count.is_none()
            && self.locking_clause.is_empty()
            && self.with_clause.is_none();
        if !only_a_select_list {
            return None;
        }
        self.target_list
            .iter()
            .map(|target| match target.node.as_ref()? {
                NodeEnum::ResTarget(target) if target.name.is_empty() => target.val.as_deref(),
                _ => None,
            })
            .collect()
    }
}
