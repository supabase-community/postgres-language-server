use pgls_query::protobuf::CreateForeignTableStmt;

use super::prelude::*;

pub(super) fn emit_create_foreign_table_stmt(e: &mut EventEmitter, n: &CreateForeignTableStmt) {
    e.group_start();

    e.token(TokenKind::CREATE_KW);
    e.space();
    e.token(TokenKind::FOREIGN_KW);
    e.space();
    e.token(TokenKind::TABLE_KW);

    // Emit the base CREATE TABLE structure
    if let Some(ref base) = n.base_stmt {
        if base.if_not_exists {
            e.space();
            emit_if_not_exists(e);
        }

        // Emit table name
        if let Some(ref relation) = base.relation {
            e.space();
            super::emit_range_var(e, relation);
        }

        // PARTITION OF parent_table, which only a partition has a bound for
        let partition = base.inh_relations.first().zip(base.partbound.as_ref());
        if let Some((parent, _)) = partition {
            e.line(crate::emitter::LineType::SoftOrSpace);
            e.token(TokenKind::PARTITION_KW);
            e.space();
            e.token(TokenKind::OF_KW);
            e.space();
            emit_node(e, parent);
        }

        // Column definitions, always in parentheses unless a partition has none
        if partition.is_none() || !base.table_elts.is_empty() {
            e.space();
            e.token(TokenKind::L_PAREN);
            if !base.table_elts.is_empty() {
                e.indent_start();
                e.line(crate::emitter::LineType::Soft);
                emit_comma_separated_list(e, &base.table_elts, emit_node);
                e.indent_end();
                e.line(crate::emitter::LineType::Soft);
            }
            e.token(TokenKind::R_PAREN);
        }

        if let Some((_, partbound)) = partition {
            // Partition bound spec (DEFAULT or FOR VALUES ...)
            e.line(crate::emitter::LineType::SoftOrSpace);
            super::emit_partition_bound_spec(e, partbound);
        } else if !base.inh_relations.is_empty() {
            e.line(crate::emitter::LineType::SoftOrSpace);
            e.token(TokenKind::INHERITS_KW);
            e.space();
            emit_parenthesized_list(e, &base.inh_relations, emit_node);
        }
    }

    // SERVER clause
    e.space();
    e.token(TokenKind::SERVER_KW);
    e.space();
    emit_identifier_maybe_quoted(e, &n.servername);

    // OPTIONS clause
    if !n.options.is_empty() {
        e.space();
        emit_options_clause(e, &n.options);
    }

    e.group_end();
}
