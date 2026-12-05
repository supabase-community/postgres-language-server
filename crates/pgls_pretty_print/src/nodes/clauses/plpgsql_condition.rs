//! A condition of `RAISE` and of an exception handler.

use crate::nodes::prelude::*;

/// Emits a condition: a name, or `SQLSTATE '22012'`, which PL/pgSQL keeps as the code, five
/// digits or capital letters, which no name is.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2400
pub(crate) fn emit_plpgsql_condition(e: &mut EventEmitter, condname: &str) {
    let is_sqlstate = condname.len() == 5
        && condname
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase());
    if is_sqlstate {
        emit_keyword(e, "SQLSTATE");
        e.space();
        emit_single_quoted_str(e, condname);
    } else {
        emit_plpgsql_name(e, condname);
    }
}
