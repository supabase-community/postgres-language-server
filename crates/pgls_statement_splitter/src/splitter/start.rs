use pgls_lexer::SyntaxKind;

use super::{Splitter, is_col_id};

/// A keyword that starts a statement, unless it continues the statement before it, see
/// [`Splitter::statement_start`]. Each has a dedicated splitter function called from
/// [`super::common::statement`].
pub(crate) struct StatementStart {
    kind: SyntaxKind,
    /// Whether it starts a query, which is what follows the CTEs of a `WITH` that continues the
    /// statement, e.g. `PREPARE p AS WITH ... SELECT`.
    pub(crate) query: bool,
    /// The tokens after which it continues the statement, by context: an embedded query, e.g.
    /// `CREATE VIEW v AS SELECT`, or a privilege or event list, e.g. `GRANT INSERT, UPDATE` or
    /// `BEFORE INSERT OR UPDATE`.
    after: &'static [&'static [SyntaxKind]],
    /// The statements in which it never starts one, by their first keyword, see
    /// [`Splitter::unknown`].
    within: &'static [SyntaxKind],
}

/// The query of `CREATE VIEW v AS`, `PREPARE p AS`, `DECLARE c CURSOR FOR` and a rule's `DO
/// [ALSO | INSTEAD]`. `FOR` also precedes the command of a policy, `FOR INSERT`, and a lock,
/// `FOR UPDATE`.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12107
const EMBEDDED_QUERY: &[SyntaxKind] = &[
    SyntaxKind::AS_KW,
    SyntaxKind::FOR_KW,
    SyntaxKind::DO_KW,
    SyntaxKind::ALSO_KW,
    SyntaxKind::INSTEAD_KW,
];

/// The most parts of a qualified name, `catalog.schema.table`; Postgres rejects more.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19372
const QUALIFIED_NAME_PARTS_MAX: usize = 3;

/// A privilege of `GRANT` or `REVOKE`, e.g. `GRANT INSERT, UPDATE`.
const PRIVILEGE: &[SyntaxKind] = &[
    SyntaxKind::GRANT_KW,
    SyntaxKind::REVOKE_KW,
    SyntaxKind::COMMA,
];

/// The event of a rule, `ON INSERT`, or a trigger, `BEFORE INSERT` or `INSTEAD OF INSERT`; a
/// `MERGE` action, `WHEN MATCHED THEN UPDATE`; a lock, `FOR NO KEY UPDATE` or `LOCK t IN SHARE
/// UPDATE EXCLUSIVE MODE`. After the `OR` of `BEFORE INSERT OR UPDATE`, the keyword is an
/// operand, see [`Splitter::at_operand`]: `OR` is also a column label, as in `SELECT x OR`.
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12469
const DML_EVENT: &[SyntaxKind] = &[
    SyntaxKind::ON_KW,
    SyntaxKind::BEFORE_KW,
    SyntaxKind::AFTER_KW,
    SyntaxKind::OF_KW,
    SyntaxKind::THEN_KW,
    SyntaxKind::KEY_KW,
    SyntaxKind::SHARE_KW,
];

/// The objects of `ALTER`, e.g. `ALTER TABLE`, `ALTER PROCEDURAL LANGUAGE` or `ALTER LARGE OBJECT`.
/// They're followed by the object's name, so a statement keyword after one is a name, e.g. in
/// `CREATE DOMAIN update text`, see [`Splitter::at_operand`].
///
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L9386
pub(super) const ALTER_OBJECTS: &[SyntaxKind] = &[
    SyntaxKind::AGGREGATE_KW,
    SyntaxKind::COLLATION_KW,
    SyntaxKind::CONVERSION_KW,
    SyntaxKind::DATABASE_KW,
    SyntaxKind::DEFAULT_KW,
    SyntaxKind::DOMAIN_KW,
    SyntaxKind::EVENT_KW,
    SyntaxKind::EXTENSION_KW,
    SyntaxKind::FOREIGN_KW,
    SyntaxKind::FUNCTION_KW,
    SyntaxKind::GROUP_KW,
    SyntaxKind::INDEX_KW,
    SyntaxKind::LANGUAGE_KW,
    SyntaxKind::LARGE_KW,
    SyntaxKind::MATERIALIZED_KW,
    SyntaxKind::OPERATOR_KW,
    SyntaxKind::POLICY_KW,
    SyntaxKind::PROCEDURAL_KW,
    SyntaxKind::PROCEDURE_KW,
    SyntaxKind::PUBLICATION_KW,
    SyntaxKind::ROLE_KW,
    SyntaxKind::ROUTINE_KW,
    SyntaxKind::RULE_KW,
    SyntaxKind::SCHEMA_KW,
    SyntaxKind::SEQUENCE_KW,
    SyntaxKind::SERVER_KW,
    SyntaxKind::STATISTICS_KW,
    SyntaxKind::SUBSCRIPTION_KW,
    SyntaxKind::SYSTEM_KW,
    SyntaxKind::TABLE_KW,
    SyntaxKind::TABLESPACE_KW,
    SyntaxKind::TEXT_KW,
    SyntaxKind::TRIGGER_KW,
    SyntaxKind::TYPE_KW,
    SyntaxKind::USER_KW,
    SyntaxKind::VIEW_KW,
];

static STATEMENT_STARTS: &[StatementStart] = &[
    StatementStart {
        kind: SyntaxKind::WITH_KW,
        query: false,
        after: &[EMBEDDED_QUERY],
        // The query of `INSERT INTO`. A clause of `ALTER`, e.g. `ALTER ROLE r WITH ...`, is no
        // CTE, see [`Splitter::at_cte`].
        within: &[SyntaxKind::INSERT_KW],
    },
    StatementStart {
        kind: SyntaxKind::SELECT_KW,
        query: true,
        // A set operation, `UNION [ALL | DISTINCT]`, `INTERSECT` or `EXCEPT`, a `BEGIN ATOMIC`
        // body, or the event of a rule.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12935
        after: &[
            EMBEDDED_QUERY,
            PRIVILEGE,
            &[
                SyntaxKind::UNION_KW,
                SyntaxKind::ALL_KW,
                SyntaxKind::DISTINCT_KW,
                SyntaxKind::INTERSECT_KW,
                SyntaxKind::EXCEPT_KW,
                SyntaxKind::ATOMIC_KW,
                SyntaxKind::ON_KW,
            ],
        ],
        // The query of `INSERT INTO`.
        within: &[SyntaxKind::INSERT_KW],
    },
    StatementStart {
        kind: SyntaxKind::INSERT_KW,
        query: true,
        // No privilege: as a privilege or a role, `insert` is followed by `ON`, `TO`, `FROM`, `,`
        // or `(`, never by the `INTO` that makes it a statement start. After a `,`, it's a column,
        // e.g. in `select a, insert into t`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L7762
        after: &[EMBEDDED_QUERY, DML_EVENT],
        within: &[],
    },
    StatementStart {
        kind: SyntaxKind::UPDATE_KW,
        query: true,
        after: &[EMBEDDED_QUERY, PRIVILEGE, DML_EVENT],
        within: &[],
    },
    StatementStart {
        kind: SyntaxKind::DELETE_KW,
        query: true,
        after: &[EMBEDDED_QUERY, PRIVILEGE, DML_EVENT],
        within: &[],
    },
    StatementStart {
        kind: SyntaxKind::CREATE_KW,
        query: false,
        after: &[PRIVILEGE],
        // In a `CREATE SCHEMA`, it starts a statement unless it creates an element of the
        // schema, see [`Splitter::at_schema_element`].
        within: &[],
    },
    StatementStart {
        kind: SyntaxKind::ALTER_KW,
        query: false,
        // A privilege, e.g. `REVOKE [GRANT OPTION FOR] ALTER SYSTEM ON PARAMETER ...`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L7754
        after: &[&[
            SyntaxKind::GRANT_KW,
            SyntaxKind::REVOKE_KW,
            SyntaxKind::FOR_KW,
        ]],
        // A clause of `ALTER TABLE`, `ALTER [COLUMN] c ...`, follows the table's name or a `,`,
        // where the statement before it is unfinished or needs an operand, so it continues the
        // statement, see [`Splitter::after_unfinished_statement`] and [`Splitter::at_operand`].
        // After a finished `ALTER` statement, `ALTER` starts one.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L2426
        within: &[],
    },
];

impl Splitter<'_> {
    /// The keywords any statement can start with: those Postgres' grammar reads first, the first
    /// keywords of `toplevel_stmt`. Most of them are names too, e.g. a column `comment`, so unlike
    /// those of [`STATEMENT_STARTS`] they don't start a statement where a `;` is missing, only
    /// after a blank line in a parenthesis that's never closed, see [`Splitter::parenthesis`].
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L986
    pub(crate) const FIRST_KEYWORDS: &[SyntaxKind] = &[
        SyntaxKind::ABORT_KW,
        SyntaxKind::ALTER_KW,
        SyntaxKind::ANALYSE_KW,
        SyntaxKind::ANALYZE_KW,
        SyntaxKind::BEGIN_KW,
        SyntaxKind::CALL_KW,
        SyntaxKind::CHECKPOINT_KW,
        SyntaxKind::CLOSE_KW,
        SyntaxKind::CLUSTER_KW,
        SyntaxKind::COMMENT_KW,
        SyntaxKind::COMMIT_KW,
        SyntaxKind::COPY_KW,
        SyntaxKind::CREATE_KW,
        SyntaxKind::DEALLOCATE_KW,
        SyntaxKind::DECLARE_KW,
        SyntaxKind::DELETE_KW,
        SyntaxKind::DISCARD_KW,
        SyntaxKind::DO_KW,
        SyntaxKind::DROP_KW,
        SyntaxKind::END_KW,
        SyntaxKind::EXECUTE_KW,
        SyntaxKind::EXPLAIN_KW,
        SyntaxKind::FETCH_KW,
        SyntaxKind::GRANT_KW,
        SyntaxKind::IMPORT_KW,
        SyntaxKind::INSERT_KW,
        SyntaxKind::LISTEN_KW,
        SyntaxKind::LOAD_KW,
        SyntaxKind::LOCK_KW,
        SyntaxKind::MERGE_KW,
        SyntaxKind::MOVE_KW,
        SyntaxKind::NOTIFY_KW,
        SyntaxKind::PREPARE_KW,
        SyntaxKind::REASSIGN_KW,
        SyntaxKind::REFRESH_KW,
        SyntaxKind::REINDEX_KW,
        SyntaxKind::RELEASE_KW,
        SyntaxKind::RESET_KW,
        SyntaxKind::REVOKE_KW,
        SyntaxKind::ROLLBACK_KW,
        SyntaxKind::SAVEPOINT_KW,
        SyntaxKind::SECURITY_KW,
        SyntaxKind::SELECT_KW,
        SyntaxKind::SET_KW,
        SyntaxKind::SHOW_KW,
        SyntaxKind::START_KW,
        SyntaxKind::TABLE_KW,
        SyntaxKind::TRUNCATE_KW,
        SyntaxKind::UNLISTEN_KW,
        SyntaxKind::UPDATE_KW,
        SyntaxKind::VACUUM_KW,
        SyntaxKind::VALUES_KW,
        SyntaxKind::WITH_KW,
    ];
}

#[cfg(feature = "testing")]
impl crate::SplitResult {
    /// The keywords at which the splitter starts a statement, see [`STATEMENT_STARTS`], and those
    /// of the blocks it skips, see [`Splitter::block`], for tests that put them where Postgres
    /// reads a name.
    pub fn statement_keywords() -> impl Iterator<Item = SyntaxKind> {
        STATEMENT_STARTS
            .iter()
            .map(|start| start.kind)
            .chain(Splitter::BLOCK_KEYWORDS)
    }
}

impl StatementStart {
    /// The statement start of `kind`, if it's a keyword in [`STATEMENT_STARTS`].
    pub(crate) fn of(kind: SyntaxKind) -> Option<&'static StatementStart> {
        STATEMENT_STARTS.iter().find(|start| start.kind == kind)
    }

    /// Whether the keyword continues the statement after the token `prev`, or as the query after
    /// CTEs if `cte_query`. Where `prev` is a name that ends a finished statement instead, e.g.
    /// `SET geqo = on` or `CLOSE ALL`, the keyword starts one, see
    /// [`Splitter::after_finished_statement`].
    pub(crate) fn continues_after(&self, prev: Option<SyntaxKind>, cte_query: bool) -> bool {
        prev.is_some_and(|prev| self.after.iter().any(|tokens| tokens.contains(&prev)))
            || (self.query && cte_query)
    }
}

impl Splitter<'_> {
    /// The statement keyword at the current token, if it can start a statement in the statements
    /// `within`, see [`Splitter::unknown`]: it's in [`STATEMENT_STARTS`] and no token after it
    /// makes it something else.
    pub(crate) fn statement_start(&self, within: &[SyntaxKind]) -> Option<&'static StatementStart> {
        let kind = self.current();
        let start = StatementStart::of(kind)?;
        let vetoed = start
            .within
            .iter()
            .any(|statement| within.contains(statement))
            || match (kind, self.look_ahead()) {
                // A keyword before a `.` qualifies a name, e.g. the schema in `alter.c`.
                (_, SyntaxKind::DOT) => true,
                // Only the `AS` of `PREPARE p AS` comes before an INSERT, UPDATE or DELETE, and
                // `within` holds `PREPARE` up to it, see [`Splitter::unknown`]. After any other
                // `AS`, the keyword is a column label, e.g. in `SELECT 1 AS insert INTO t`, a
                // SELECT INTO, whose `INTO` doesn't make the `SELECT` after it a query of the
                // statement. Unless that `AS` is a name itself, e.g. the label of `SELECT x AS
                // as`, see [`Splitter::after_name_keyword`].
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12107
                (SyntaxKind::INSERT_KW | SyntaxKind::UPDATE_KW | SyntaxKind::DELETE_KW, _)
                    if self.look_back() == Some(SyntaxKind::AS_KW)
                        && !self.after_name_keyword() =>
                {
                    !within.contains(&SyntaxKind::PREPARE_KW)
                }
                // The unreserved statement keywords are names too, e.g. the type in `CREATE TYPE
                // insert AS ...`, a table alias, hstore's delete() function, or in `ON COMMIT
                // DELETE ROWS`. They start a statement only before the token that has to follow
                // them there: `INSERT INTO`, `DELETE FROM`, `UPDATE [ONLY] name` and `ALTER
                // <object>`. A `SET` after `UPDATE` is either the name or the SET clause after
                // an alias, see [`Splitter::at_set_clause`].
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12239
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12427
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12497
                (SyntaxKind::INSERT_KW, next) => next != SyntaxKind::INTO_KW,
                (SyntaxKind::DELETE_KW, next) => next != SyntaxKind::FROM_KW,
                (SyntaxKind::UPDATE_KW, SyntaxKind::SET_KW) => self.at_set_clause(),
                (SyntaxKind::UPDATE_KW, next) => next != SyntaxKind::ONLY_KW && !is_col_id(next),
                (SyntaxKind::ALTER_KW, next) => !ALTER_OBJECTS.contains(&next),
                (SyntaxKind::CREATE_KW, _) => {
                    within.contains(&SyntaxKind::SCHEMA_KW) && self.at_schema_element()
                }
                // Part of a clause, e.g. `WITH ORDINALITY`, `WITH CHECK` or `WITH TIME ZONE`.
                (SyntaxKind::WITH_KW, _) => !self.at_cte(!within.contains(&SyntaxKind::ALTER_KW)),
                _ => false,
            };
        (!vetoed).then_some(start)
    }

    /// Whether the `SET` after the `UPDATE` at the current token starts the SET clause of an
    /// `UPDATE`, which makes `update` the alias of its table, e.g. `UPDATE t update SET a = 1`,
    /// rather than the table `set`, e.g. `UPDATE set SET a = 1`. A SET clause goes on with `(` or
    /// a column and `=`, `[` or `.`, neither of which can follow the table `set`. Looks at most
    /// three tokens ahead.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L12520
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13976
    fn at_set_clause(&self) -> bool {
        match self.nth(2) {
            SyntaxKind::L_PAREN => true,
            column if is_col_id(column) => matches!(
                self.nth(3),
                SyntaxKind::EQ | SyntaxKind::L_BRACK | SyntaxKind::DOT
            ),
            _ => false,
        }
    }

    /// Whether the `CREATE` at the current token creates an element of the `CREATE SCHEMA` it's
    /// in, e.g. `CREATE SCHEMA s CREATE TABLE t (...) CREATE VIEW ...`, which psql sends as one
    /// statement, up to the `;`. The elements are tables, indexes, sequences, triggers and views,
    /// so any other `CREATE` starts a statement, e.g. the second one of `CREATE SCHEMA a CREATE
    /// SCHEMA b`, and so does a `CREATE TABLE ... AS`, see [`Splitter::at_create_table_as`]. The
    /// end of the text counts as an element, so a half-written one stays in the schema. Looks at
    /// most 16 tokens ahead.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1587
    fn at_schema_element(&self) -> bool {
        // `CREATE OR REPLACE` comes before a view or a trigger.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11300
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6015
        let mut n = 1;
        if self.nth(1) == SyntaxKind::OR_KW && self.nth(2) == SyntaxKind::REPLACE_KW {
            n = 3;
        }
        // `OptTemp`, before a table, sequence or view.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L3749
        if matches!(self.nth(n), SyntaxKind::LOCAL_KW | SyntaxKind::GLOBAL_KW) {
            n += 1;
        }
        if matches!(
            self.nth(n),
            SyntaxKind::TEMPORARY_KW | SyntaxKind::TEMP_KW | SyntaxKind::UNLOGGED_KW
        ) {
            n += 1;
        }
        match self.nth(n) {
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L3612
            SyntaxKind::TABLE_KW => !self.at_create_table_as(n + 1),
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8195
            SyntaxKind::UNIQUE_KW
            | SyntaxKind::INDEX_KW
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L4946
            | SyntaxKind::SEQUENCE_KW
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6014
            | SyntaxKind::CONSTRAINT_KW
            | SyntaxKind::TRIGGER_KW
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11286
            | SyntaxKind::RECURSIVE_KW
            | SyntaxKind::VIEW_KW
            | SyntaxKind::EOF => true,
            _ => false,
        }
    }

    /// Whether the `CREATE ... TABLE` whose name is the `n`th token ahead creates a table from a
    /// query, `CREATE TABLE [IF NOT EXISTS] t [(a, b)] [USING ...] [WITH ...] ... AS ...`, rather
    /// than `CREATE TABLE [IF NOT EXISTS] t (...)`, `t OF type` or `t PARTITION OF parent`. Of
    /// the parentheses after the name, only the column list of a `CREATE TABLE ... AS` has a
    /// `,` or `)` after its first name; a column definition has a type there. The end of the
    /// text counts as no query. Looks at most up to the `n + 10`th token.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L4806
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L4837
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L4416
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L3814
    fn at_create_table_as(&self, mut n: usize) -> bool {
        if self.nth(n) == SyntaxKind::IF_KW && self.nth(n + 1) == SyntaxKind::NOT_KW {
            n += 3;
        }
        // The `qualified_name`, of at most `catalog.schema.table`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17309
        n += 1;
        for _ in 1..QUALIFIED_NAME_PARTS_MAX {
            if self.nth(n) != SyntaxKind::DOT {
                break;
            }
            n += 2;
        }
        match self.nth(n) {
            SyntaxKind::L_PAREN => {
                is_col_id(self.nth(n + 1))
                    && matches!(self.nth(n + 2), SyntaxKind::COMMA | SyntaxKind::R_PAREN)
            }
            SyntaxKind::OF_KW | SyntaxKind::PARTITION_KW | SyntaxKind::EOF => false,
            _ => true,
        }
    }

    /// Whether the `WITH` at the current token starts common table expressions, rather than
    /// being part of a clause like `COPY ... WITH (...)`, `DECLARE ... WITH HOLD` or `WITH NO
    /// DATA`. A CTE is `WITH RECURSIVE`, `WITH name (` or `WITH name AS [NOT] MATERIALIZED (`. If
    /// `end_matches`, the end of the text counts as a match, so a half-written CTE still starts a
    /// statement; not in an `ALTER`, where a name after `WITH` can end the statement, e.g.
    /// `ALTER ROLE r WITH LOGIN` or `ALTER TEXT SEARCH CONFIGURATION c ALTER MAPPING FOR word
    /// WITH simple`. Looks at most three tokens ahead.
    ///
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13040
    fn at_cte(&self, end_matches: bool) -> bool {
        match self.nth(1) {
            SyntaxKind::RECURSIVE_KW => true,
            SyntaxKind::EOF => end_matches,
            name if is_col_id(name) => match self.nth(2) {
                SyntaxKind::L_PAREN => true,
                SyntaxKind::EOF => end_matches,
                SyntaxKind::AS_KW => match self.nth(3) {
                    SyntaxKind::L_PAREN | SyntaxKind::NOT_KW | SyntaxKind::MATERIALIZED_KW => true,
                    SyntaxKind::EOF => end_matches,
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        }
    }
}
