//! The header of the PL/pgSQL `FOR` loops, `FOR target IN <source> LOOP`.

use crate::nodes::prelude::*;

/// Emits `FOR target IN <source> LOOP`, with the source on its own lines when it doesn't fit.
pub(crate) fn emit_plpgsql_for(
    e: &mut EventEmitter,
    target: i32,
    source: impl FnOnce(&mut EventEmitter),
) {
    e.group_start();
    emit_keyword(e, "FOR");
    e.space();
    emit_plpgsql_target(e, target);
    e.space();
    emit_keyword(e, "IN");
    e.indent_start();
    e.line(LineType::SoftOrSpace);
    source(e);
    e.indent_end();
    e.line(LineType::SoftOrSpace);
    emit_keyword(e, "LOOP");
    e.group_end();
}
