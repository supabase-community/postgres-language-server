use pgls_query::protobuf::{DefElem, TransactionStmt, TransactionStmtKind, a_const};

use super::prelude::*;

pub(super) fn emit_transaction_stmt(e: &mut EventEmitter, n: &TransactionStmt) {
    e.group_start();

    let kind = n.kind();

    match kind {
        TransactionStmtKind::TransStmtBegin => {
            e.token(TokenKind::BEGIN_KW);
            emit_transaction_options(e, n);
        }
        TransactionStmtKind::TransStmtStart => {
            e.token(TokenKind::START_KW);
            e.space();
            e.token(TokenKind::TRANSACTION_KW);
            emit_transaction_options(e, n);
        }
        TransactionStmtKind::TransStmtCommit => {
            e.token(TokenKind::COMMIT_KW);
            if n.chain {
                e.space();
                e.token(TokenKind::AND_KW);
                e.space();
                e.token(TokenKind::CHAIN_KW);
            }
        }
        TransactionStmtKind::TransStmtRollback => {
            e.token(TokenKind::ROLLBACK_KW);
            if n.chain {
                e.space();
                e.token(TokenKind::AND_KW);
                e.space();
                e.token(TokenKind::CHAIN_KW);
            }
        }
        TransactionStmtKind::TransStmtSavepoint => {
            e.token(TokenKind::SAVEPOINT_KW);
            if !n.savepoint_name.is_empty() {
                e.space();
                emit_identifier_maybe_quoted(e, &n.savepoint_name);
            }
        }
        TransactionStmtKind::TransStmtRelease => {
            e.token(TokenKind::RELEASE_KW);
            if !n.savepoint_name.is_empty() {
                e.space();
                e.token(TokenKind::SAVEPOINT_KW);
                e.space();
                emit_identifier_maybe_quoted(e, &n.savepoint_name);
            }
        }
        TransactionStmtKind::TransStmtRollbackTo => {
            e.token(TokenKind::ROLLBACK_KW);
            e.space();
            e.token(TokenKind::TO_KW);
            if !n.savepoint_name.is_empty() {
                e.space();
                e.token(TokenKind::SAVEPOINT_KW);
                e.space();
                emit_identifier_maybe_quoted(e, &n.savepoint_name);
            }
        }
        TransactionStmtKind::TransStmtPrepare => {
            e.token(TokenKind::PREPARE_KW);
            e.space();
            e.token(TokenKind::TRANSACTION_KW);
            e.space();
            emit_single_quoted_str(e, &n.gid);
        }
        TransactionStmtKind::TransStmtCommitPrepared => {
            e.token(TokenKind::COMMIT_KW);
            e.space();
            e.token(TokenKind::PREPARED_KW);
            e.space();
            emit_single_quoted_str(e, &n.gid);
        }
        TransactionStmtKind::TransStmtRollbackPrepared => {
            e.token(TokenKind::ROLLBACK_KW);
            e.space();
            e.token(TokenKind::PREPARED_KW);
            e.space();
            emit_single_quoted_str(e, &n.gid);
        }
        TransactionStmtKind::Undefined => {}
    }

    e.group_end();
}

fn emit_transaction_options(e: &mut EventEmitter, n: &TransactionStmt) {
    if n.options.is_empty() {
        return;
    }

    e.space();

    for (idx, option) in n.options.iter().enumerate() {
        if idx > 0 {
            e.line(LineType::SoftOrSpace);
        }

        let Some(NodeEnum::DefElem(def_elem)) = option.node.as_ref() else {
            emit_node(e, option);

            continue;
        };
        emit_transaction_option(e, def_elem);
    }
}

fn emit_transaction_option(e: &mut EventEmitter, def: &DefElem) {
    emit_with_comments_at(e, def.location, |e| match def.defname.as_str() {
        "transaction_isolation" => {
            e.token(TokenKind::ISOLATION_KW);
            emit_isolation_level(e, def);
        }
        "transaction_read_only" => {
            if let Some(flag) = def_elem_bool(def) {
                e.token(TokenKind::READ_KW);
                e.space();
                if flag {
                    e.token(TokenKind::ONLY_KW);
                } else {
                    e.token(TokenKind::WRITE_KW);
                }
            }
        }
        "transaction_deferrable" => {
            if let Some(flag) = def_elem_bool(def) {
                if flag {
                    e.token(TokenKind::DEFERRABLE_KW);
                } else {
                    e.token(TokenKind::NOT_KW);
                    e.space();
                    e.token(TokenKind::DEFERRABLE_KW);
                }
            }
        }
        _ => {
            super::emit_def_elem(e, def);
        }
    });
}

fn def_elem_bool(def: &DefElem) -> Option<bool> {
    let arg = def.arg.as_ref()?;
    match arg.node.as_ref()? {
        NodeEnum::AConst(a_const) => match a_const.val.as_ref()? {
            a_const::Val::Boolval(v) => Some(v.boolval),
            a_const::Val::Ival(i) => Some(i.ival != 0),
            _ => None,
        },
        _ => None,
    }
}

/// Emits `LEVEL` and the isolation level of `ISOLATION LEVEL`, in BEGIN, START TRANSACTION and SET
/// TRANSACTION. Call it right after `ISOLATION`.
pub(super) fn emit_isolation_level(e: &mut EventEmitter, def: &DefElem) {
    let level = def.arg.as_ref();
    // LEVEL has no node, so the comments written before it trail the option, which is at
    // ISOLATION, or lead the level. The other comments trailing the option follow LEVEL.
    e.take_trailing_comments_before_keyword_at(def.location, "level");
    if let Some(level) = level {
        emit_comments_before_keyword(e, "level", level);
    }
    e.space();
    e.token(TokenKind::LEVEL_KW);
    e.take_trailing_comments_at(def.location);

    if let Some(NodeEnum::AConst(constant)) = level.and_then(|level| level.node.as_ref())
        && let Some(a_const::Val::Sval(words)) = &constant.val
    {
        e.space();
        // The level is written as keywords rather than through emit_node, so this is the only
        // place that can emit the comments written next to it. A comment after its first keyword
        // stays before the keyword it was written before, as in `read /* x */ committed`.
        emit_with_comments_at(e, constant.location, |e| {
            for (index, word) in words.sval.split_whitespace().enumerate() {
                if index > 0 {
                    e.take_trailing_comments_before_keyword_at(
                        constant.location,
                        &word.to_ascii_lowercase(),
                    );
                    e.space();
                }
                emit_keyword(e, &word.to_uppercase());
            }
        });
    }
}
