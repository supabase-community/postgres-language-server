use pgls_query::protobuf::PLpgSqlException;

use super::prelude::*;

/// Emits a handler, `WHEN division_by_zero OR SQLSTATE '22003' THEN ...`.
pub(super) fn emit_plpgsql_exception(e: &mut EventEmitter, n: &PLpgSqlException) {
    e.line(LineType::Hard);
    e.group_start();
    emit_keyword(e, "WHEN");
    // A name that stands for several conditions has one for each.
    let mut previous: Option<&str> = None;
    for condition in &n.conditions {
        if previous == Some(condition.condname.as_str()) {
            continue;
        }
        if previous.is_some() {
            e.line(LineType::SoftOrSpace);
            emit_keyword(e, "OR");
        }
        previous = Some(&condition.condname);
        e.space();
        emit_plpgsql_condition(e, &condition.condname);
    }
    e.space();
    emit_keyword(e, "THEN");
    e.group_end();
    emit_plpgsql_stmts(e, &n.action);
}
