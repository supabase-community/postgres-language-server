use pgls_query::protobuf::{PLpgSqlDiagItem, PLpgSqlGetdiagKind};

use super::prelude::*;

/// Emits an item of `GET DIAGNOSTICS`, `n = ROW_COUNT`, on a line of its own if the list breaks.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1112
pub(super) fn emit_plpgsql_diag_item(e: &mut EventEmitter, n: &PLpgSqlDiagItem) {
    let item = match n.kind() {
        PLpgSqlGetdiagKind::PlpgsqlGetdiagRowCount => "ROW_COUNT",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagRoutineOid => "PG_ROUTINE_OID",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagContext => "PG_CONTEXT",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorContext => "PG_EXCEPTION_CONTEXT",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorDetail => "PG_EXCEPTION_DETAIL",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagErrorHint => "PG_EXCEPTION_HINT",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagReturnedSqlstate => "RETURNED_SQLSTATE",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagColumnName => "COLUMN_NAME",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagConstraintName => "CONSTRAINT_NAME",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagDatatypeName => "PG_DATATYPE_NAME",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagMessageText => "MESSAGE_TEXT",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagTableName => "TABLE_NAME",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagSchemaName => "SCHEMA_NAME",
        PLpgSqlGetdiagKind::PlpgsqlGetdiagKindUndefined => {
            debug_assert!(false, "GET DIAGNOSTICS item without a kind");
            return;
        }
    };
    e.line(LineType::SoftOrSpace);
    emit_plpgsql_target(e, n.target);
    e.space();
    e.token(TokenKind::IDENT("=".to_string()));
    e.space();
    emit_keyword(e, item);
}
