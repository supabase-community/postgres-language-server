use pgls_query::protobuf::{PLpgSqlRaiseOption, PLpgSqlRaiseOptionType};

use super::prelude::*;

/// Emits an option of `RAISE ... USING`, `HINT = 'check p'`, on a line of its own if the list breaks.
pub(super) fn emit_plpgsql_raise_option(e: &mut EventEmitter, n: &PLpgSqlRaiseOption) {
    let name = match n.opt_type() {
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionErrcode => "ERRCODE",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionMessage => "MESSAGE",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionDetail => "DETAIL",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionHint => "HINT",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionColumn => "COLUMN",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionConstraint => "CONSTRAINT",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionDatatype => "DATATYPE",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionTable => "TABLE",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseoptionSchema => "SCHEMA",
        PLpgSqlRaiseOptionType::PlpgsqlRaiseOptionTypeUndefined => {
            debug_assert!(false, "RAISE option without a type");
            return;
        }
    };
    e.line(LineType::SoftOrSpace);
    emit_keyword(e, name);
    e.space();
    e.token(TokenKind::IDENT("=".to_string()));
    e.space();
    match &n.expr {
        Some(expr) => emit_plpgsql_expr(e, expr),
        None => debug_assert!(false, "RAISE option without a value"),
    }
}
