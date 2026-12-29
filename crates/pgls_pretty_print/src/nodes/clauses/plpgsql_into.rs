//! `INTO [STRICT] target` of a PL/pgSQL statement.

use crate::nodes::prelude::*;

/// Whether `INTO` requires exactly one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strictness {
    Strict,
    NotStrict,
}

impl Strictness {
    /// The strictness of a statement's `strict` flag.
    pub(crate) fn of(strict: bool) -> Self {
        if strict {
            Self::Strict
        } else {
            Self::NotStrict
        }
    }
}

/// Emits `INTO [STRICT] target`.
pub(crate) fn emit_plpgsql_into(e: &mut EventEmitter, target: i32, strictness: Strictness) {
    emit_keyword(e, "INTO");
    if strictness == Strictness::Strict {
        e.space();
        emit_keyword(e, "STRICT");
    }
    e.space();
    emit_plpgsql_target(e, target);
}
