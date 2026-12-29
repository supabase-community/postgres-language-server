use pgls_query::protobuf::AlterRoleStmt;

use super::emit_role_spec;
use super::prelude::*;

pub(super) fn emit_alter_role_stmt(e: &mut EventEmitter, n: &AlterRoleStmt) {
    e.group_start();

    e.token(TokenKind::ALTER_KW);
    e.space();

    // Check if this is ALTER GROUP ... ADD/DROP USER (for group membership changes)
    // This is indicated by having a "rolemembers" option with a non-zero action. ALTER GROUP has no
    // other options: with some, it is `ALTER ROLE a SUPERUSER USER b`.
    let rolemembers_opt = match n.options.as_slice() {
        [opt] => Some(opt).filter(|opt| {
            matches!(
                opt.node.as_ref(),
                Some(NodeEnum::DefElem(def)) if def.defname == "rolemembers"
            )
        }),
        _ => None,
    };
    let is_member_change = rolemembers_opt.is_some() && n.action != 0;

    if is_member_change {
        // This is ALTER GROUP ... ADD/DROP USER syntax (deprecated but still supported)
        e.token(TokenKind::GROUP_KW);
        e.space();

        if let Some(ref role) = n.role {
            emit_role_spec(e, role);
        }

        e.line(LineType::SoftOrSpace);
        if n.action > 0 {
            e.token(TokenKind::ADD_KW);
        } else {
            e.token(TokenKind::DROP_KW);
        }
        e.space();
        e.token(TokenKind::USER_KW);

        // Emit the member list from the "rolemembers" option
        if let Some(opt) = rolemembers_opt
            && let Some(NodeEnum::DefElem(def)) = opt.node.as_ref()
            && let Some(ref arg) = def.arg
        {
            e.space();
            emit_node(e, arg);
        }
    } else {
        // Standard ALTER ROLE syntax
        e.token(TokenKind::ROLE_KW);
        e.space();

        if let Some(ref role) = n.role {
            emit_role_spec(e, role);
        }
        // Emit role options with line breaks for regular ALTER ROLE
        if !n.options.is_empty() {
            e.indent_start();
            for opt in &n.options {
                if let Some(NodeEnum::DefElem(def)) = opt.node.as_ref() {
                    e.line(LineType::SoftOrSpace);
                    emit_role_option(e, def);
                }
            }
            e.indent_end();
        }
    }

    e.group_end();
}
