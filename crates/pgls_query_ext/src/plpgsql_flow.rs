//! Where control can go in a PL/pgSQL function: which statements it can reach, which statements
//! it can continue after, whether it can reach the end of the body, and which statements run in
//! an exception handler or in a subtransaction.
//!
//! The analysis only claims that control can't get somewhere when no path leads there, whatever
//! the values of the conditions: an `IF` continues if any of its branches does, a `WHILE` or `FOR`
//! loop always may (it may run zero times), and a `LOOP` only through an `EXIT` that targets it.
//! Only conditions that are constants count ([`PLpgSqlExpr::constant`]), where `NULL` is no more
//! true than `false`: a branch of an `IF` or `CASE` whose condition is `true` is always taken, so
//! control never takes the branches after it, nor a branch whose condition is `false` or `NULL`.
//! A `WHILE true` is a `LOOP`, an integer `FOR` with constant bounds that runs its body at least
//! once continues only if its body does, or through an `EXIT` or a `CONTINUE` that targets it,
//! and control never reaches the body of a `WHILE false` or of an integer `FOR` whose constant
//! bounds skip it, or raise an error, as a `NULL` or a bound beyond the range of `integer` does.
//! An exception handler may run after any statement of its block, since nearly every statement
//! can raise, so a block continues if its body or any of its handlers does. Unlike plpgsql_check,
//! it doesn't match the conditions of the handlers with the errors that the block raises: other
//! statements of the block can raise those too.
//!
//! Like PL/pgSQL ([`exec_stmts`]), a statement leaves its list when it is a `RETURN`, a `RAISE` of
//! level `EXCEPTION`, an `EXIT` or a `CONTINUE` without `WHEN`, or a statement all of whose paths
//! end in one of these.
//!
//! [`exec_stmts`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1996
//! [`PLpgSqlExpr::constant`]: pgls_query::protobuf::PLpgSqlExpr::constant

use pgls_query::ForiRuns;
use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, PLpgSqlStmtBlock, p_lpg_sql_stmt::Node,
};

/// How many steps [`PlpgsqlFlow::of`] takes at most: one per statement, branch and compound
/// statement, plus the compound statements an `EXIT` leaves. A body with this many statements
/// takes Postgres minutes to compile, so a walk that gets this far is broken.
const FLOW_STEPS_MAX: usize = 10_000_000;

/// Where control can go in a PL/pgSQL function, see the module documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlpgsqlFlow {
    /// One per statement of [`PLpgSqlFunction::statements`], in its order, like
    /// [`PlpgsqlLocations::statements`](crate::plpgsql_body::PlpgsqlLocations::statements).
    pub statements: Vec<StatementFlow>,
    /// Whether control can reach the end of the body without a `RETURN` of the body. PL/pgSQL
    /// adds a `RETURN` at the end of functions without a result, of procedures and of `DO`
    /// blocks ([`add_dummy_return`]); it doesn't count as one.
    ///
    /// [`add_dummy_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
    pub falls_off_end: bool,
}

/// Where control can go at one statement of a PL/pgSQL function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementFlow {
    /// Whether control can reach the statement from the start of the function.
    pub reachable: bool,
    /// Whether control, once at the statement, can continue with the statement after it. Not for
    /// a `RETURN`, a `RAISE EXCEPTION`, or an `EXIT` or `CONTINUE` without `WHEN`.
    pub continues: bool,
    /// The statement before it in the same list of statements, like the body of a loop, as an
    /// index into [`PlpgsqlFlow::statements`]. `None` for the first statement of a list. Control
    /// reaches the first statement of a list whenever it reaches the statement that has the list,
    /// its [`Self::parent`], unless that is a loop that never runs its body, or an `IF` or `CASE`
    /// that never takes the branch.
    pub previous: Option<usize>,
    /// The first statement of the list of statements the statement is in, as an index into
    /// [`PlpgsqlFlow::statements`]: the same for all statements of a list.
    pub list: usize,
    /// The compound statement whose list of statements the statement is in, as an index into
    /// [`PlpgsqlFlow::statements`]. `None` for the statements of the function's block.
    pub parent: Option<usize>,
    /// Whether the statement is in the statements of an exception handler, at any depth: where
    /// the error being handled is known to `RAISE` without parameters and to
    /// `GET STACKED DIAGNOSTICS` ([`exec_stmt_block`] sets `cur_error` while a handler runs).
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1919
    pub in_handler: bool,
    /// Whether the statement is in the body of a block with an `EXCEPTION` clause, at any depth:
    /// it runs in the subtransaction of that block ([`exec_stmt_block`]), which a `COMMIT` or
    /// `ROLLBACK` can't end. The statements of the block's handlers run after its subtransaction
    /// ended.
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1663
    pub in_subtransaction: bool,
}

/// The statement that last assigns a variable before a statement runs, see
/// [`PlpgsqlFlow::last_assignment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastAssignment {
    /// The statement with this index into [`PlpgsqlFlow::statements`].
    Statement(usize),
    /// No statement: the variable has the value it starts with, the value of a parameter or the
    /// default of a variable.
    Initial,
    /// Not certain.
    Unknown,
}

/// A compound statement whose lists of statements the walk of [`PlpgsqlFlow::of`] is in.
struct Frame<'f> {
    /// The statement's index, `None` for the block of the function.
    index: Option<usize>,
    /// The label that an `EXIT` can name, empty if there is none.
    label: &'f str,
    /// Whether an `EXIT` without a label leaves it.
    is_loop: bool,
    /// Whether control continues after it once it reached the end of one of its lists, `false`
    /// only for `LOOP` and `WHILE true`, whose body starts over.
    end_continues: bool,
    /// Its lists of statements, in the order of [`PLpgSqlStmt::children`], and whether control
    /// can enter each, once at the compound statement: not the body of a loop that never runs it,
    /// nor a branch that is never taken.
    lists: Vec<(&'f [PLpgSqlStmt], bool)>,
    list: usize,
    position: usize,
    /// The statement before `position` in the current list.
    previous: Option<usize>,
    /// Whether control can reach the statement at `position`, once at the compound statement.
    live: bool,
    /// Whether control can reach the compound statement from the start of the function.
    reachable: bool,
    /// Whether the compound statement is in an exception handler, see
    /// [`StatementFlow::in_handler`].
    in_handler: bool,
    /// Whether the compound statement is in a subtransaction, see
    /// [`StatementFlow::in_subtransaction`].
    in_subtransaction: bool,
    /// Whether the lists after the first are exception handlers: those of a block.
    has_handlers: bool,
    /// Whether control continues after the statement: from the end of a list or by an `EXIT`.
    continues: bool,
}

impl<'f> Frame<'f> {
    fn block(index: Option<usize>, block: &'f PLpgSqlStmtBlock, reachable: bool) -> Self {
        let handlers = block
            .exceptions
            .iter()
            .flat_map(|exceptions| &exceptions.exc_list);
        let lists = std::iter::once(block.body.as_slice())
            .chain(handlers.map(|handler| handler.action.as_slice()))
            .map(|list| (list, true))
            .collect();
        Self {
            has_handlers: true,
            ..Self::new(index, &block.label, false, true, lists, reachable)
        }
    }

    fn new(
        index: Option<usize>,
        label: &'f str,
        is_loop: bool,
        end_continues: bool,
        lists: Vec<(&'f [PLpgSqlStmt], bool)>,
        reachable: bool,
    ) -> Self {
        Self {
            index,
            label,
            is_loop,
            end_continues,
            live: lists.first().is_none_or(|&(_, entered)| entered),
            lists,
            list: 0,
            position: 0,
            previous: None,
            reachable,
            in_handler: false,
            in_subtransaction: false,
            has_handlers: false,
            continues: false,
        }
    }

    /// Whether the statements of the current list are in an exception handler.
    fn list_in_handler(&self) -> bool {
        self.in_handler || (self.has_handlers && self.list > 0)
    }

    /// Whether the statements of the current list are in a subtransaction: the body of a block
    /// with handlers.
    fn list_in_subtransaction(&self) -> bool {
        self.in_subtransaction || (self.has_handlers && self.list == 0 && self.lists.len() > 1)
    }

    /// The frame of the compound statement `stmt`, `None` if it has no statements nested in it.
    fn of(index: usize, stmt: &'f PLpgSqlStmt, reachable: bool) -> Option<Self> {
        let frame = |label, is_loop, end_continues, lists| {
            Self::new(Some(index), label, is_loop, end_continues, lists, reachable)
        };
        // These loops may run zero times, or never run their body (not `entered`).
        let loop_frame = |label, body: &'f [PLpgSqlStmt], entered| Self {
            continues: true,
            ..frame(label, true, true, vec![(body, entered)])
        };
        Some(match stmt.node.as_ref()? {
            Node::StmtBlock(block) => Self::block(Some(index), block, reachable),
            // Without `ELSE`, control continues when no condition holds: an empty `ELSE`.
            Node::StmtIf(stmt) => frame(
                "",
                false,
                true,
                Self::branches(
                    std::iter::once((stmt.cond.as_ref(), stmt.then_body.as_slice())).chain(
                        stmt.elsif_list
                            .iter()
                            .map(|elsif| (elsif.cond.as_ref(), elsif.stmts.as_slice())),
                    ),
                    Some(&stmt.else_body),
                ),
            ),
            // Without `ELSE`, a `CASE` that matches no `WHEN` raises `case_not_found`
            // ([`exec_stmt_case`]). The `WHEN`s of a `CASE` with an expression compare it with
            // theirs, and are no constants.
            //
            // [`exec_stmt_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2556
            Node::StmtCase(stmt) => frame(
                "",
                false,
                true,
                Self::branches(
                    stmt.case_when_list
                        .iter()
                        .map(|when| (when.expr.as_ref(), when.stmts.as_slice())),
                    stmt.have_else.then_some(stmt.else_stmts.as_slice()),
                ),
            ),
            Node::StmtLoop(stmt) => {
                frame(&stmt.label, true, false, vec![(stmt.body.as_slice(), true)])
            }
            Node::StmtWhile(stmt) => match stmt.constant_condition() {
                Some(true) => frame(&stmt.label, true, false, vec![(stmt.body.as_slice(), true)]),
                Some(false) => loop_frame(&stmt.label, &stmt.body, false),
                None => loop_frame(&stmt.label, &stmt.body, true),
            },
            Node::StmtFori(stmt) => match stmt.runs() {
                Some(ForiRuns::Body) => {
                    frame(&stmt.label, true, true, vec![(stmt.body.as_slice(), true)])
                }
                Some(ForiRuns::Never) => loop_frame(&stmt.label, &stmt.body, false),
                // Control neither enters the body nor continues after the loop.
                Some(ForiRuns::Raises) => {
                    frame(&stmt.label, true, true, vec![(stmt.body.as_slice(), false)])
                }
                None => loop_frame(&stmt.label, &stmt.body, true),
            },
            Node::StmtFors(stmt) => loop_frame(&stmt.label, &stmt.body, true),
            Node::StmtForc(stmt) => loop_frame(&stmt.label, &stmt.body, true),
            Node::StmtForeachA(stmt) => loop_frame(&stmt.label, &stmt.body, true),
            Node::StmtDynfors(stmt) => loop_frame(&stmt.label, &stmt.body, true),
            _ => return None,
        })
    }

    /// The lists of the branches of an `IF` or a `CASE`, from their conditions and their
    /// statements, and of its `ELSE`, and whether control can take each: unless the condition
    /// of the branch is `false` or `NULL`, or that of a branch before it is `true`
    /// ([`PLpgSqlExpr::constant_condition`]). Parses the conditions up to the first `true` one.
    fn branches(
        conditions: impl Iterator<Item = (Option<&'f PLpgSqlExpr>, &'f [PLpgSqlStmt])>,
        otherwise: Option<&'f [PLpgSqlStmt]>,
    ) -> Vec<(&'f [PLpgSqlStmt], bool)> {
        let mut taken = false;
        let mut lists: Vec<(&'f [PLpgSqlStmt], bool)> = conditions
            .map(|(condition, body)| {
                let holds = condition
                    .filter(|_| !taken)
                    .and_then(PLpgSqlExpr::constant_condition);
                let entered = !taken && holds != Some(false);
                taken |= holds == Some(true);
                (body, entered)
            })
            .collect();
        lists.extend(otherwise.map(|body| (body, !taken)));
        lists
    }
}

impl PlpgsqlFlow {
    /// Where control can go in `function`.
    ///
    /// Takes O(statements + depth of the statements each `EXIT` leaves), with an explicit stack,
    /// and a parse of the condition of each `WHILE`, `IF`, `ELSIF` and `WHEN` of a `CASE`
    /// without an expression, and of the bounds of each integer `FOR`.
    pub fn of(function: &PLpgSqlFunction) -> Self {
        let Some(action) = &function.action else {
            return Self::default();
        };
        let mut statements: Vec<StatementFlow> = Vec::new();
        let mut stack = vec![Frame::block(None, action, true)];
        let mut steps = 0usize;
        while let Some(frame) = stack.last_mut() {
            steps += 1;
            if steps > FLOW_STEPS_MAX {
                tracing::warn!(
                    "stopped following the control flow of a PL/pgSQL function after {FLOW_STEPS_MAX} steps"
                );
                return Self::unknown(function);
            }
            let list = frame
                .lists
                .get(frame.list)
                .map(|&(list, _)| list)
                .unwrap_or_default();
            let Some(stmt) = list.get(frame.position) else {
                frame.continues |= frame.live && frame.end_continues;
                if frame.list + 1 < frame.lists.len() {
                    frame.list += 1;
                    frame.position = 0;
                    frame.previous = None;
                    frame.live = frame
                        .lists
                        .get(frame.list)
                        .is_some_and(|&(_, entered)| entered);
                    continue;
                }
                let Some(done) = stack.pop() else { break };
                let Some(parent) = stack.last_mut() else {
                    return Self {
                        statements,
                        falls_off_end: done.continues,
                    };
                };
                if let Some(index) = done.index
                    && let Some(flow) = statements.get_mut(index)
                {
                    flow.continues = done.continues;
                }
                parent.live &= done.continues;
                continue;
            };
            frame.position += 1;
            let index = statements.len();
            let reachable = frame.reachable && frame.live;
            let in_handler = frame.list_in_handler();
            let in_subtransaction = frame.list_in_subtransaction();
            let previous = frame.previous.replace(index);
            let list = previous
                .and_then(|previous| statements.get(previous))
                .map_or(index, |previous| previous.list);
            statements.push(StatementFlow {
                reachable,
                continues: true,
                previous,
                list,
                parent: frame.index,
                in_handler,
                in_subtransaction,
            });
            if let Some(nested) = Frame::of(index, stmt, reachable) {
                stack.push(Frame {
                    in_handler,
                    in_subtransaction,
                    ..nested
                });
                continue;
            }
            let continues = match &stmt.node {
                // The `RETURN` that PL/pgSQL adds is on line 0, and is no `RETURN` of the body.
                Some(Node::StmtReturn(stmt)) => stmt.lineno == 0,
                Some(Node::StmtRaise(stmt)) => !stmt.raises_error(),
                Some(Node::StmtExit(exit)) => {
                    steps += Self::exit(&mut stack, &exit.label, exit.is_exit);
                    exit.cond.is_some()
                }
                _ => true,
            };
            if let Some(frame) = stack.last_mut() {
                frame.live &= continues;
            }
            if let Some(flow) = statements.get_mut(index) {
                flow.continues = continues;
            }
        }
        Self::unknown(function)
    }

    /// Marks the statement that an `EXIT` with `label` at the top of `stack` leaves as one that
    /// control continues after, if control can reach the `EXIT` from it. A `CONTINUE` (not
    /// `is_exit`) only leaves a loop that may end after a run, not a `LOOP`. Returns the number
    /// of frames it looked at.
    fn exit(stack: &mut [Frame], label: &str, is_exit: bool) -> usize {
        let target = stack.iter().rposition(|frame| {
            if label.is_empty() {
                frame.is_loop
            } else {
                frame.label == label
            }
        });
        let Some(target) = target else {
            // PL/pgSQL rejects an `EXIT` outside a loop or with a label of no enclosing statement.
            return stack.len();
        };
        let frames = stack.get_mut(target..).unwrap_or_default();
        if frames.iter().all(|frame| frame.live)
            && let Some(frame) = frames.first_mut()
            && (is_exit || frame.end_continues)
        {
            frame.continues = true;
        }
        stack.len() - target
    }

    /// Whether control passes the statement `before` on every path from the start of the function
    /// to the statement `at`, both indices into [`Self::statements`]: `before` comes before `at`,
    /// or before a compound statement that `at` is in, in the same list of statements. Control
    /// enters a list at its first statement and leaves it only after the statement it is at, so it
    /// passes each statement before the one it reaches, also when a loop starts its body over.
    /// Not a statement of another list of the same compound statement, like a branch of an `IF`
    /// or a block's body for its exception handlers.
    ///
    /// Takes O(depth of `at`).
    pub fn passes(&self, before: usize, at: usize) -> bool {
        let Some(list) = self.statements.get(before).map(|flow| flow.list) else {
            return false;
        };
        let mut current = Some(at);
        while let Some(index) = current {
            let Some(flow) = self.statements.get(index) else {
                return false;
            };
            if flow.list == list {
                return before < index;
            }
            current = flow.parent;
        }
        false
    }

    /// The statement that assigns the variable `dno` last before control reaches the statement
    /// `at`, on every path to it. `statements` are the statements of the function, in the order
    /// of [`Self::statements`], and `assignments` the indices of those that may assign the
    /// variable, sorted.
    ///
    /// The walk goes back from `at` through the statements before it in its list, then to the
    /// compound statement that has the list, and so on, like control comes there:
    ///
    /// - A statement without statements of its own that assigns the variable is the last one.
    ///   One with statements that may assign it, like an `IF` or a `FOR` loop that may run its
    ///   body zero times, isn't certain.
    /// - The body of a loop starts over after any of its statements, so a loop whose statements
    ///   assign the variable after `at`, or `at` itself, or in another branch of an `IF` that
    ///   `at` is in, isn't certain, but a `FOR` or `FOREACH` loop over the variable assigns it
    ///   before each run of its body.
    /// - An exception handler of a block runs after any statement of the block's body, so one
    ///   whose block's body assigns the variable isn't certain.
    /// - A block that declares the variable assigns it its default when it starts
    ///   ([`exec_stmt_block`]), and at the start of the function each variable has its initial
    ///   value.
    ///
    /// Takes O(depth of `at` × (log of the assignments + depth of `at`)): the statements before
    /// a statement in its list, with the statements in them, are those from the list's first
    /// one up to it.
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1663
    pub fn last_assignment(
        &self,
        statements: &[&PLpgSqlStmt],
        dno: usize,
        assignments: &[usize],
        at: usize,
    ) -> LastAssignment {
        self.last_assignment_before(statements, dno, assignments, at, false)
    }

    /// The statement that assigns the variable `dno` last before control reaches the statement
    /// `at` the first time, on every path to it, like [`Self::last_assignment`], which answers
    /// for every time.
    ///
    /// A loop doesn't start over before control first reaches `at` in it, unless a run of its body
    /// may end without reaching `at`, and then only the statements that such a run reaches may
    /// come before. That run passes the statements before `at` in its list, which the walk looks
    /// at anyway, but not those after it, nor the statements in them: a run reaches those only
    /// through `at`. Any other statement of the loop's body may come before `at`, like one after
    /// an `IF` or a nested loop that `at` is in, or in another branch of that `IF`.
    /// PL/pgSQL keeps the variables of a loop's body from one run to the next
    /// ([`exec_stmt_loop`]), so a record that no statement assigns before `at` on its first visit
    /// is not assigned there.
    ///
    /// Takes O(depth of `at` × (log of the assignments + depth of `at`)), like
    /// [`Self::last_assignment`].
    ///
    /// [`exec_stmt_loop`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2643
    pub fn last_assignment_on_first_visit(
        &self,
        statements: &[&PLpgSqlStmt],
        dno: usize,
        assignments: &[usize],
        at: usize,
    ) -> LastAssignment {
        self.last_assignment_before(statements, dno, assignments, at, true)
    }

    /// The walk of [`Self::last_assignment`], or of [`Self::last_assignment_on_first_visit`] if
    /// `first_visit`.
    fn last_assignment_before(
        &self,
        statements: &[&PLpgSqlStmt],
        dno: usize,
        assignments: &[usize],
        at: usize,
        first_visit: bool,
    ) -> LastAssignment {
        let assigns = |index: usize| assignments.binary_search(&index).is_ok();
        let first_from = |start: usize| assignments.partition_point(|&index| index < start);
        // The last assignment in `range`.
        let last_in = |range: std::ops::Range<usize>| {
            first_from(range.end)
                .checked_sub(1)
                .and_then(|last| assignments.get(last))
                .copied()
                .filter(|&index| index >= range.start)
        };
        if self.statements.len() != statements.len() {
            return LastAssignment::Unknown;
        }
        // The first assignment at or after `at` that may come before it in a loop: on the first
        // visit, not one of `at`'s list from `at` on, which are numbered right after it.
        let mut later = first_from(at);
        if first_visit && let Some(list) = self.statements.get(at).map(|flow| flow.list) {
            later += assignments
                .get(later..)
                .unwrap_or_default()
                .partition_point(|&index| self.in_list(index, list).is_some());
        }
        let mut current = at;
        loop {
            let Some(flow) = self.statements.get(current) else {
                return LastAssignment::Unknown;
            };
            if let Some(last) = last_in(flow.list..current) {
                // The statement of the list that it is, or is in.
                let is_last = self.in_list(last, flow.list) == Some(last)
                    && statements
                        .get(last)
                        .is_some_and(|stmt| stmt.children().is_empty());
                return if is_last {
                    LastAssignment::Statement(last)
                } else {
                    LastAssignment::Unknown
                };
            }
            let Some(parent) = flow.parent else {
                // The handlers of the function's block, after its body, which starts at 0.
                if flow.list != 0 && last_in(0..flow.list).is_some() {
                    return LastAssignment::Unknown;
                }
                return LastAssignment::Initial;
            };
            match statements.get(parent).and_then(|stmt| stmt.node.as_ref()) {
                Some(Node::StmtBlock(block)) => {
                    // A handler, after the body, which starts after the block.
                    if flow.list != parent + 1 && last_in(parent + 1..flow.list).is_some() {
                        return LastAssignment::Unknown;
                    }
                    if block
                        .initvarnos
                        .iter()
                        .any(|&varno| usize::try_from(varno).ok() == Some(dno))
                    {
                        return LastAssignment::Initial;
                    }
                }
                Some(
                    Node::StmtLoop(_)
                    | Node::StmtWhile(_)
                    | Node::StmtFori(_)
                    | Node::StmtFors(_)
                    | Node::StmtForc(_)
                    | Node::StmtDynfors(_)
                    | Node::StmtForeachA(_),
                ) => {
                    if assigns(parent) {
                        return LastAssignment::Statement(parent);
                    }
                    // An assignment of the body before `at` that the walk didn't come by is in
                    // another branch of a statement that `at` is in, which an earlier run may
                    // take. The statements of the loop come after it, so the first assignment
                    // that may come before `at` outside the loop has none of the loop after it.
                    if last_in(parent + 1..at).is_some()
                        || assignments
                            .get(later)
                            .is_some_and(|&index| self.in_list(index, flow.list).is_some())
                    {
                        return LastAssignment::Unknown;
                    }
                }
                _ => {}
            }
            current = parent;
        }
    }

    /// The statement of the list of statements that starts with the statement `list` that the
    /// statement `index` is, or is in, at any depth, both indices into [`Self::statements`].
    /// Takes O(depth of `index`).
    fn in_list(&self, index: usize, list: usize) -> Option<usize> {
        let mut current = Some(index);
        while let Some(statement) = current {
            let flow = self.statements.get(statement)?;
            if flow.list == list {
                return Some(statement);
            }
            current = flow.parent;
        }
        None
    }

    /// The flow of `function` when it can't be followed: every statement may be reached,
    /// continued after and be in an exception handler, and none is known to be in a
    /// subtransaction.
    fn unknown(function: &PLpgSqlFunction) -> Self {
        let statements = function
            .statements()
            .enumerate()
            .map(|(index, _)| StatementFlow {
                reachable: true,
                continues: true,
                previous: None,
                list: index,
                parent: None,
                in_handler: true,
                in_subtransaction: false,
            })
            .collect();
        Self {
            statements,
            falls_off_end: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use pgls_test_utils::scaling::{CpuTime, LinearTime};

    use super::{FLOW_STEPS_MAX, LastAssignment, PlpgsqlFlow};

    impl PlpgsqlFlow {
        /// The first statement of each piece of unreachable code: the statements that control
        /// can't reach although it can reach the statement before them in their list, or, for the
        /// first statement of a list, the statement that has the list, see
        /// [`StatementFlow::previous`](super::StatementFlow::previous).
        fn unreachable(&self) -> impl Iterator<Item = usize> + '_ {
            self.statements
                .iter()
                .enumerate()
                .filter(|(_, flow)| {
                    !flow.reachable
                        && flow
                            .previous
                            .or(flow.parent)
                            .and_then(|previous| self.statements.get(previous))
                            .is_some_and(|previous| previous.reachable)
                })
                .map(|(index, _)| index)
        }
    }

    /// The flow of the one function of `sql`.
    fn flow_of(sql: &str) -> (PlpgsqlFlow, Vec<i32>) {
        let function = pgls_query::parse_plpgsql(sql)
            .unwrap()
            .into_functions()
            .remove(0);
        let flow = PlpgsqlFlow::of(&function);
        let lines: Vec<i32> = function.statements().map(|stmt| stmt.lineno()).collect();
        assert_eq!(flow.statements.len(), lines.len(), "one per statement");
        (flow, lines)
    }

    /// The lines of the starts of unreachable code in the body of a function returning `int`,
    /// and whether control can reach its end.
    fn unreachable(body: &str) -> (Vec<i32>, bool) {
        let (flow, lines) = flow_of(&format!(
            "create function f(a int) returns int language plpgsql as $${body}\n$$"
        ));
        let unreachable = flow
            .unreachable()
            .map(|index| lines[index])
            .filter(|lineno| *lineno > 0)
            .collect();
        (unreachable, flow.falls_off_end)
    }

    #[test]
    fn statements_after_a_return_or_an_error_are_unreachable() {
        assert_eq!(
            unreachable("begin\n return 1;\n a := 2;\n a := 3;\nend"),
            (vec![3], false)
        );
        assert_eq!(
            unreachable("begin\n raise exception 'x';\n return 1;\nend"),
            (vec![3], false)
        );
        // Other levels only report a message.
        assert_eq!(
            unreachable("begin\n raise notice 'x';\n return 1;\nend"),
            (vec![], false)
        );
        assert_eq!(unreachable("begin\n a := 1;\nend"), (vec![], true));
    }

    #[test]
    fn branches_continue_if_any_of_them_does() {
        let body =
            "begin\n if a > 0 then\n  return 1;\n else\n  return 2;\n end if;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![7], false));
        let body = "begin\n if a > 0 then\n  return 1;\n elsif a < 0 then\n  a := 1;\n else\n  return 2;\n end if;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![], false));
        // Without `ELSE`, control continues when the condition doesn't hold.
        let body = "begin\n if a > 0 then\n  return 1;\n end if;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![], false));
        // A `CASE` without `ELSE` raises when no `WHEN` matches.
        let body = "begin\n case a\n  when 1 then return 1;\n  when 2 then return 2;\n end case;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![6], false));
        let body = "begin\n case a\n  when 1 then return 1;\n  else\n end case;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![], false));
    }

    #[test]
    fn loops_continue_unless_they_are_endless() {
        // `LOOP` only ends by an `EXIT`.
        let body = "begin\n loop\n  a := a + 1;\n end loop;\n return 1;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        let body = "begin\n loop\n  exit when a > 0;\n end loop;\n return 1;\nend";
        assert_eq!(unreachable(body), (vec![], false));
        // `CONTINUE` starts the loop over.
        let body = "begin\n loop\n  a := a + 1;\n  continue when a = 1;\n  return a;\n end loop;\n return 3;\nend";
        assert_eq!(unreachable(body), (vec![7], false));
        // The `EXIT` leaves the inner loop only.
        let body =
            "begin\n loop\n  loop\n   exit;\n  end loop;\n  return 1;\n end loop;\n return 2;\nend";
        assert_eq!(unreachable(body), (vec![8], false));
        // An `EXIT` that can't be reached doesn't leave the loop.
        let body = "begin\n loop\n  return 1;\n  exit;\n end loop;\n return 2;\nend";
        assert_eq!(unreachable(body), (vec![4, 6], false));
        // An `EXIT` with a label leaves the statement with that label.
        let body = "begin\n <<outer>> loop\n  loop\n   exit outer;\n  end loop;\n end loop;\n return 1;\nend";
        assert_eq!(unreachable(body), (vec![], false));
        let body = "begin\n <<b>> begin\n  exit b;\n  a := 1;\n end;\n return 1;\nend";
        assert_eq!(unreachable(body), (vec![4], false));
        // Other loops may run zero times.
        let body = "begin\n for i in 1..a loop\n  return i;\n end loop;\n while a > 0 loop\n  return a;\n end loop;\n return 1;\nend";
        assert_eq!(unreachable(body), (vec![], false));
    }

    #[test]
    fn loops_with_constant_conditions_run_their_body() {
        // `WHILE true` only ends by an `EXIT`, like `LOOP`.
        let body = "begin\n while true loop\n  return 1;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        let body =
            "begin\n while true loop\n  exit when a > 0;\n  return 1;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        // `CONTINUE` starts it over.
        let body = "begin\n while true loop\n  continue;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        // An integer `FOR` with constant bounds runs its body at least once, if the lower bound
        // is at most the upper one, or at least with `REVERSE`.
        let body = "begin\n for i in 1..3 loop\n  return i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        let body = "begin\n for i in reverse 3..-1 loop\n  return i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        // It ends after its last run, and a `CONTINUE` may start no further run.
        let body = "begin\n for i in 1..3 loop\n  a := i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        let body = "begin\n for i in 1..3 loop\n  continue;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        let body = "begin\n <<outer>> for i in 1..3 loop\n  loop\n   continue outer;\n  end loop;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        // Anything else may be false or `NULL`.
        let body = "begin\n while 1 = 1 loop\n  return 1;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        let body = "begin\n for i in 1..a loop\n  return i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![], true));
    }

    #[test]
    fn loops_with_constant_conditions_skip_their_body() {
        // An integer `FOR` whose lower bound is above the upper one, or below with `REVERSE`,
        // and a `WHILE false` never run their body.
        let body = "begin\n for i in 3..1 loop\n  return i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![3], true));
        let body = "begin\n for i in reverse 1..3 loop\n  return i;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![3], true));
        let body = "begin\n while false loop\n  return 1;\n end loop;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![3], true));
        // A `NULL` condition isn't true either.
        for condition in [
            "null",
            "not null",
            "null::boolean",
            "(not null)::pg_catalog.bool",
        ] {
            let body =
                format!("begin\n while {condition} loop\n  return 1;\n end loop;\n a := 1;\nend");
            assert_eq!(unreachable(&body), (vec![3], true), "{condition}");
        }
        // Only the first statement of the body, and an `EXIT` in it leaves nothing.
        let body = "begin\n <<b>> begin\n  for i in 3..1 loop\n   a := i;\n   exit b;\n  end loop;\n  return 1;\n end;\n return 2;\nend";
        assert_eq!(unreachable(body), (vec![4, 9], false));
        // The body of a loop that control can't reach is part of that piece.
        let body = "begin\n return 1;\n for i in 3..1 loop\n  a := i;\n end loop;\nend";
        assert_eq!(unreachable(body), (vec![3], false));
    }

    #[test]
    fn constants_are_folded_without_a_catalog() {
        let runs = "begin\n while {} loop\n  return 1;\n end loop;\n a := 1;\nend";
        // Parentheses, `NOT` on a boolean and casts to `boolean`, also `pg_catalog.bool`.
        for condition in [
            "(true)",
            "not false",
            "not (not true)",
            "true::boolean",
            "cast(true as boolean)",
            "(not false)::pg_catalog.bool",
        ] {
            let body = runs.replace("{}", condition);
            assert_eq!(unreachable(&body), (vec![5], false), "{condition}");
        }
        for condition in ["not true", "false::boolean"] {
            let body = runs.replace("{}", condition);
            assert_eq!(unreachable(&body), (vec![3], true), "{condition}");
        }
        // Operators can be redefined, and `bool` is looked up in the search path, which can
        // put a schema before `pg_catalog`. A string or `NULL` isn't a boolean literal.
        for condition in [
            "true = true",
            "true and true",
            "true::bool",
            "1::boolean",
            "'t'",
            "'t'::boolean",
            "null::bool",
            "true::boolean[]",
        ] {
            let body = runs.replace("{}", condition);
            assert_eq!(unreachable(&body), (vec![], true), "{condition}");
        }
        let runs = "begin\n for i in {} loop\n  return i;\n end loop;\n a := 1;\nend";
        // A minus before an integer literal is part of it, also with parentheses, and casts to
        // `int` or `integer`, and to `smallint` and `bigint`. Beyond the range of `integer`, the
        // literal is a `bigint`, which fits the loop's `integer` here.
        for bounds in [
            "-3..-1",
            "- 3..(-(1))",
            "(1)..3",
            "1::int..3::integer",
            "cast(1 as int)..3",
            "1::bigint..3::smallint",
            "1::pg_catalog.int8..(3)::pg_catalog.int2",
            "-2147483648..2147483647",
            "(-2147483648)::bigint::int..-2147483647",
        ] {
            let body = runs.replace("{}", bounds);
            assert_eq!(unreachable(&body), (vec![5], false), "{bounds}");
        }
        for bounds in ["-1..-3", "3::int..1", "3::smallint..cast(1 as bigint)"] {
            let body = runs.replace("{}", bounds);
            assert_eq!(unreachable(&body), (vec![3], true), "{bounds}");
        }
        // A bound beyond the range of `integer`, as a `bigint` or a `numeric`, a cast out of the
        // range of its type, and `NULL` raise an error.
        for bounds in [
            "1..2147483648",
            "-2147483649..1",
            "1..99999999999999999999",
            "1..40000::smallint",
            "2147483648::int..3",
            "9223372036854775808::bigint..3",
            "null..3",
            "1..null::int",
            "a..null",
        ] {
            let body = runs.replace("{}", bounds);
            assert_eq!(unreachable(&body), (vec![3, 5], false), "{bounds}");
        }
        // `-1::int` is the operator `-` on `1::int`, and a cast from `numeric` rounds.
        for bounds in [
            "1..1 + 1",
            "+1..3",
            "-1::int..3",
            "1::int4..3",
            "1::int8..3",
            "1.5::int..3",
            "1::numeric..3",
        ] {
            let body = runs.replace("{}", bounds);
            assert_eq!(unreachable(&body), (vec![], true), "{bounds}");
        }
    }

    #[test]
    fn branches_with_constant_conditions() {
        // A branch whose condition is `true` is always taken, and the branches after it never.
        let body = "begin\n if true then\n  return 1;\n else\n  a := 1;\n end if;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![5, 7], false));
        let body = "begin\n if true then\n  return 1;\n end if;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![5], false));
        let body = "begin\n if a > 0 then\n  return 1;\n elsif not false then\n  return 2;\n elsif a < 0 then\n  a := 1;\n else\n  a := 2;\n end if;\n a := 3;\nend";
        assert_eq!(unreachable(body), (vec![7, 9, 11], false));
        // A branch whose condition is `false` or `NULL` is never taken.
        let body = "begin\n if false then\n  return 1;\n end if;\n return 2;\nend";
        assert_eq!(unreachable(body), (vec![3], false));
        let body = "begin\n if null then\n  return 1;\n elsif a > 0 then\n  return 2;\n else\n  return 3;\n end if;\n a := 1;\nend";
        assert_eq!(unreachable(body), (vec![3, 9], false));
        // The statements of a branch that isn't taken are one piece.
        let body = "begin\n if false then\n  if a > 0 then\n   return 1;\n  end if;\n  a := 1;\n end if;\n return 2;\nend";
        assert_eq!(unreachable(body), (vec![3], false));
        // A `CASE` without a matching `WHEN` and without `ELSE` raises `case_not_found`.
        let body = "begin\n case\n  when false then return 1;\n  when true then a := 1;\n  else return 2;\n end case;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![3, 5], true));
        let body = "begin\n case\n  when null then return 1;\n end case;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![3, 5], false));
        // The `WHEN`s of a `CASE` with an expression compare it, which is no constant.
        let body = "begin\n case true\n  when false then return 1;\n  else a := 1;\n end case;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![], true));
        // Anything else may be false or `NULL`.
        let body = "begin\n if 1 = 1 then\n  return 1;\n end if;\n a := 2;\nend";
        assert_eq!(unreachable(body), (vec![], true));
    }

    #[test]
    fn exception_handlers_may_run_after_any_statement() {
        let body = "begin\n begin\n  return 1;\n exception when others then\n  a := 2;\n end;\n return a;\nend";
        assert_eq!(unreachable(body), (vec![], false));
        let body = "begin\n begin\n  raise division_by_zero;\n exception when data_exception then\n  return -1;\n end;\n return 0;\nend";
        assert_eq!(unreachable(body), (vec![7], false));
        // plpgsql_check reports the `RETURN 0`: no handler matches `division_by_zero`. But the
        // `INSERT` may raise `unique_violation`.
        let body = "begin\n begin\n  insert into t values (a);\n  raise division_by_zero;\n exception when unique_violation then\n  null;\n end;\n return 0;\nend";
        assert_eq!(unreachable(body), (vec![], false));
    }

    #[test]
    fn statements_of_exception_handlers_are_in_a_handler() {
        let (flow, lines) = flow_of(
            "create function f() returns void language plpgsql as $$begin
 raise notice 'a';
 begin
  raise notice 'b';
 exception when others then
  if true then
   raise;
  end if;
 end;
 raise notice 'c';
exception when others then
 begin
  raise;
 exception when others then
  raise;
 end;
end
$$",
        );
        let in_handler: Vec<(i32, bool)> = lines
            .into_iter()
            .zip(&flow.statements)
            .filter(|(lineno, _)| *lineno > 0)
            .map(|(lineno, flow)| (lineno, flow.in_handler))
            .collect();
        assert_eq!(
            in_handler,
            [
                (1, false),
                (2, false),
                (3, false),
                (4, false),
                (6, true),
                (7, true),
                (10, false),
                (12, true),
                (13, true),
                (15, true),
            ]
        );
    }

    #[test]
    fn statements_of_blocks_with_handlers_are_in_a_subtransaction() {
        let (flow, lines) = flow_of(
            "create procedure p() language plpgsql as $$begin
 commit;
 begin
  commit;
  begin
   commit;
  end;
 exception when others then
  commit;
 end;
 begin
  begin
   null;
  exception when others then
   commit;
  end;
 exception when others then
  null;
 end;
end
$$",
        );
        let in_subtransaction: Vec<i32> = lines
            .into_iter()
            .zip(&flow.statements)
            .filter(|(lineno, flow)| *lineno > 0 && flow.in_subtransaction)
            .map(|(lineno, _)| lineno)
            .collect();
        // `NULL` is no statement.
        assert_eq!(in_subtransaction, [4, 5, 6, 12, 15]);
    }

    #[test]
    fn statements_before_in_the_same_list_are_passed() {
        let (flow, lines) = flow_of(
            "create function f(a int) returns void language plpgsql as $$begin
 a := 1;
 if a > 0 then
  a := 2;
  loop
   a := 3;
  end loop;
 else
  a := 4;
 end if;
 begin
  a := 5;
 exception when others then
  a := 6;
 end;
 a := 7;
end
$$",
        );
        let at = |lineno: i32| lines.iter().position(|line| *line == lineno).unwrap();
        let passes = |before: i32, to: i32| flow.passes(at(before), at(to));
        // Before the statement, or before a compound statement that it is in.
        assert!(passes(2, 3));
        assert!(passes(2, 6));
        assert!(passes(4, 6));
        assert!(passes(2, 16));
        // Not after it, not in another branch or the body for its handler, and not inside a
        // statement before it.
        assert!(!passes(3, 2));
        assert!(!passes(4, 9));
        assert!(!passes(12, 14));
        assert!(!passes(4, 16));
        assert!(!passes(6, 16));
        assert!(!passes(2, 2));
    }

    #[test]
    fn the_last_assignment_on_every_path() {
        let sql = "create function f(p text, c boolean) returns void language plpgsql as $$
declare v text;
begin
 v := p;
 perform v;
 if c then
  v := 'a';
 end if;
 perform v;
 for i in 1..2 loop
  perform v;
  v := 'b';
 end loop;
 for v in select 'c' loop
  perform v;
 end loop;
 begin
  v := 'd';
  perform v;
 exception when others then
  perform v;
 end;
 declare w text := v;
 begin
  perform w;
  if c then
   perform w;
  end if;
 end;
 p := 'e';
 perform p;
exception when others then
 perform p;
end
$$";
        let last = |name: &str, lineno: i32| last_assignment_line(sql, name, lineno, false);
        // The statement before, not an `IF` that may assign it.
        assert_eq!(last("v", 5), Some(4));
        assert_eq!(last("v", 9), None);
        // A loop whose body assigns it after, and a loop over the variable.
        assert_eq!(last("v", 11), None);
        assert_eq!(last("v", 15), Some(14));
        // A block's body, and its handler after a body that assigns it.
        assert_eq!(last("v", 19), Some(18));
        assert_eq!(last("v", 21), None);
        // The default of a block's variable, also in a branch.
        assert_eq!(last("w", 25), Some(0));
        assert_eq!(last("w", 27), Some(0));
        // A parameter, and the function's handler after a body that assigns it.
        assert_eq!(last("p", 4), Some(0));
        assert_eq!(last("p", 31), Some(30));
        assert_eq!(last("p", 33), None);
    }

    #[test]
    fn the_last_assignment_on_the_first_visit() {
        let sql = "create function f(c boolean) returns void language plpgsql as $$
declare a text; b text; d text; e text;
begin
 loop
  perform a;
  a := 'a';
  exit;
 end loop;
 while c loop
  if c then
   perform b;
  end if;
  b := 'b';
 end loop;
 for i in 1..2 loop
  for j in 1..2 loop
   perform d;
   if c then
    d := 'd';
   end if;
  end loop;
 end loop;
 loop
  if c then
   e := 'e';
  else
   perform e;
  end if;
 end loop;
end
$$";
        let last = |name: &str, lineno: i32| last_assignment_line(sql, name, lineno, false);
        let first = |name: &str, lineno: i32| last_assignment_line(sql, name, lineno, true);
        // A run reaches the statements after it in its list only through it, at any depth of
        // nested loops.
        assert_eq!(last("a", 5), None);
        assert_eq!(first("a", 5), Some(0));
        assert_eq!(last("d", 17), None);
        assert_eq!(first("d", 17), Some(0));
        // A run may skip it in the `IF`, and still assign the variable after the `IF`.
        assert_eq!(first("b", 11), None);
        // An earlier run may take another branch of the `IF`, also one before it.
        assert_eq!(last("e", 27), None);
        assert_eq!(first("e", 27), None);
    }

    /// The line of the statement that assigns the variable `name` last before the statement on
    /// `lineno` of the one function of `sql`, see [`PlpgsqlFlow::last_assignment`], or of
    /// [`PlpgsqlFlow::last_assignment_on_first_visit`] if `first_visit`: 0 for its initial value,
    /// `None` if not certain.
    fn last_assignment_line(sql: &str, name: &str, lineno: i32, first_visit: bool) -> Option<i32> {
        let function = pgls_query::parse_plpgsql(sql)
            .unwrap()
            .into_functions()
            .remove(0);
        let flow = PlpgsqlFlow::of(&function);
        let statements: Vec<_> = function.statements().collect();
        let lines: Vec<i32> = statements.iter().map(|stmt| stmt.lineno()).collect();
        let at = lines.iter().position(|line| *line == lineno).unwrap();
        let dno = function
            .datums
            .iter()
            .position(|datum| datum.name() == Some(name))
            .unwrap();
        let assignments: Vec<usize> = statements
            .iter()
            .enumerate()
            .filter(|(_, stmt)| {
                stmt.targets()
                    .into_iter()
                    .any(|target| target == dno || function.datums[target].members().contains(&dno))
            })
            .map(|(index, _)| index)
            .collect();
        let last = if first_visit {
            flow.last_assignment_on_first_visit(&statements, dno, &assignments, at)
        } else {
            flow.last_assignment(&statements, dno, &assignments, at)
        };
        match last {
            LastAssignment::Statement(index) => Some(lines[index]),
            LastAssignment::Initial => Some(0),
            LastAssignment::Unknown => None,
        }
    }

    #[test]
    fn unreachable_code_is_reported_once_per_piece() {
        // Only the `IF`, not the statements of its branches.
        let body =
            "begin\n return 1;\n if a > 0 then\n  a := 1;\n  return 2;\n  a := 3;\n end if;\nend";
        assert_eq!(unreachable(body), (vec![3], false));
    }

    #[test]
    fn the_return_that_plpgsql_adds_is_not_a_return_of_the_body() {
        let (flow, lines) = flow_of(
            "create function f() returns void language plpgsql as $$begin\n return;\nend\n$$",
        );
        assert_eq!(lines, [2]);
        assert!(!flow.falls_off_end);
        let (flow, lines) =
            flow_of("do $$begin\n raise notice 'x';\nexception when others then\n null;\nend\n$$");
        // PL/pgSQL wraps a block with handlers in a block of its own, the function's, with the
        // `RETURN` after it.
        assert_eq!(lines, [1, 2, 0]);
        assert!(flow.falls_off_end);
        assert_eq!(flow.unreachable().count(), 0);
    }

    /// Following the control flow takes O(statements), with an explicit stack.
    #[test]
    fn nested_statements_are_followed_without_recursion() {
        // libpg_query doesn't serialize deeper trees.
        let depth = 40;
        let body = format!(
            "begin\n{}return 1;\n{}a := 1;\nend",
            "loop\n".repeat(depth),
            "end loop;\n".repeat(depth)
        );
        let (unreachable, falls_off_end) = unreachable(&body);
        assert_eq!(unreachable.len(), 1);
        assert!(!falls_off_end);
    }

    /// Following the control flow takes O(statements). 20,000 statements, 5,000 of them `WHILE`
    /// loops whose condition takes a parse and 5,000 `IF`s whose condition has an operator, which
    /// takes none, take about 140 ms in a debug build and 25 ms in a release build. With
    /// conditions without an operator, like `IF found`, that take a parse, about 300 ms and 60 ms.
    #[test]
    fn many_statements_are_followed_in_linear_time() {
        LinearTime::new(
            "following the control flow",
            // libpg_query takes time quadratic in the length of a body: 11 s for 65,536
            // statements and 43 s for 131,072 in a release build. The body repeats the
            // statements of one parsed `IF` instead.
            |repeats| {
                let mut function = pgls_query::parse_plpgsql(
                    "create function f(a int) returns int language plpgsql as $$
begin
if a > 0 then
 a := 1;
else
 while true loop
  exit when a > 1;
 end loop;
end if;
return 1;
end$$",
                )
                .unwrap()
                .into_functions()
                .remove(0);
                let body = &mut function.action.as_mut().unwrap().body;
                assert_eq!(body.len(), 2, "the `IF` and the `RETURN`: {body:?}");
                let unit = body.remove(0);
                body.splice(0..0, std::iter::repeat_n(unit, repeats));
                (repeats, function)
            },
            |(repeats, function)| {
                let start = CpuTime::now();
                let flow = PlpgsqlFlow::of(function);
                let elapsed = start.elapsed();
                assert_eq!(flow.statements.len(), repeats * 4 + 1);
                assert_eq!(flow.unreachable().count(), 0);
                elapsed
            },
        )
        .assert();
    }

    /// The last assignment before each of many statements of a list, on every visit and on the
    /// first, is found without walking back through the statements between them.
    #[test]
    fn last_assignments_are_found_in_linear_time() {
        LinearTime::new(
            "finding the last assignments",
            |repeats| {
                let mut function = pgls_query::parse_plpgsql(
                    "create function f(a text) returns void language plpgsql as $$
begin
a := 'x';
perform a;
end$$",
                )
                .unwrap()
                .into_functions()
                .remove(0);
                let body = &mut function.action.as_mut().unwrap().body;
                let unit = body.remove(1);
                body.splice(1..1, std::iter::repeat_n(unit, repeats));
                function
            },
            |function| {
                let flow = PlpgsqlFlow::of(function);
                let statements: Vec<_> = function.statements().collect();
                let start = CpuTime::now();
                for at in 1..statements.len() {
                    assert_eq!(
                        flow.last_assignment(&statements, 0, &[0], at),
                        LastAssignment::Statement(0)
                    );
                    assert_eq!(
                        flow.last_assignment_on_first_visit(&statements, 0, &[0], at),
                        LastAssignment::Statement(0)
                    );
                }
                start.elapsed()
            },
        )
        // A repeat takes one step of the flow, and above `FLOW_STEPS_MAX` the flow gives up, so
        // that no assignment is certain.
        .repeats_at_most(FLOW_STEPS_MAX)
        .assert();
    }
}
