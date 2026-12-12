use crate::protobuf::{PLpgSqlDiagItem, PLpgSqlGetdiagKind};

impl PLpgSqlDiagItem {
    /// The name of the type in `pg_catalog` of the value that `GET DIAGNOSTICS` assigns to the
    /// item's variable ([`exec_stmt_getdiag`]): `int8` for `ROW_COUNT`, `oid` for
    /// `PG_ROUTINE_OID`, and `text` for the others.
    ///
    /// [`exec_stmt_getdiag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2410
    pub fn value_type_name(&self) -> Option<&'static str> {
        match self.kind() {
            PLpgSqlGetdiagKind::PlpgsqlGetdiagKindUndefined => None,
            PLpgSqlGetdiagKind::PlpgsqlGetdiagRowCount => Some("int8"),
            PLpgSqlGetdiagKind::PlpgsqlGetdiagRoutineOid => Some("oid"),
            PLpgSqlGetdiagKind::PlpgsqlGetdiagContext
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorContext
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorDetail
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorHint
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagReturnedSqlstate
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagColumnName
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagConstraintName
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagDatatypeName
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagMessageText
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagTableName
            | PLpgSqlGetdiagKind::PlpgsqlGetdiagSchemaName => Some("text"),
        }
    }
}
