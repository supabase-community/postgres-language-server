use crate::protobuf::{TransactionStmt, TransactionStmtKind};

impl TransactionStmt {
    /// The command tag of the statement, like `COMMIT` for `END`, which Postgres names it by in
    /// its errors ([`CreateCommandTag`]).
    ///
    /// [`CreateCommandTag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2415
    pub fn command_tag(&self) -> Option<&'static str> {
        Some(match self.kind() {
            TransactionStmtKind::TransStmtBegin => "BEGIN",
            TransactionStmtKind::TransStmtStart => "START TRANSACTION",
            TransactionStmtKind::TransStmtCommit => "COMMIT",
            TransactionStmtKind::TransStmtRollback | TransactionStmtKind::TransStmtRollbackTo => {
                "ROLLBACK"
            }
            TransactionStmtKind::TransStmtSavepoint => "SAVEPOINT",
            TransactionStmtKind::TransStmtRelease => "RELEASE",
            TransactionStmtKind::TransStmtPrepare => "PREPARE TRANSACTION",
            TransactionStmtKind::TransStmtCommitPrepared => "COMMIT PREPARED",
            TransactionStmtKind::TransStmtRollbackPrepared => "ROLLBACK PREPARED",
            TransactionStmtKind::Undefined => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeEnum;

    #[test]
    fn command_tags() {
        let tags: Vec<_> = [
            "begin",
            "start transaction",
            "end",
            "abort",
            "rollback to savepoint s",
            "prepare transaction 'x'",
        ]
        .into_iter()
        .map(|sql| match crate::parse(sql).unwrap().into_root() {
            Some(NodeEnum::TransactionStmt(stmt)) => stmt.command_tag(),
            _ => panic!("expected a transaction statement: {sql}"),
        })
        .collect();
        assert_eq!(
            tags,
            [
                Some("BEGIN"),
                Some("START TRANSACTION"),
                Some("COMMIT"),
                Some("ROLLBACK"),
                Some("ROLLBACK"),
                Some("PREPARE TRANSACTION"),
            ]
        );
    }
}
