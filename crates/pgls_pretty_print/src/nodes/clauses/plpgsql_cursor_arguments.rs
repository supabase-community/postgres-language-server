//! The arguments of a bound cursor in `OPEN` and `FOR ... IN cursor`.

use pgls_query::{Identifier, PLpgSqlExprSql, protobuf::PLpgSqlExpr};
use pgls_text_size::TextRange;

use crate::nodes::prelude::*;

/// Emits `(a, b)`, `(k := a)` or `(k => a)` in the order and notation they are written in, of
/// which PL/pgSQL builds the select list `a, b` or `a AS k`, in the order of the cursor's
/// parameters. PL/pgSQL checks the syntax of each argument but not of the list it builds, which
/// may not parse: `(lo from t, 2)` builds `lo from t, 2` and `(k := materialized p)` builds
/// `materialized p AS k`. The values of such a list stay as written, which builds the same list;
/// the values of a list that parses are formatted.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
pub(crate) fn emit_plpgsql_cursor_arguments(e: &mut EventEmitter, argquery: &PLpgSqlExpr) {
    e.token(TokenKind::L_PAREN);
    let (Some(body), Some(arguments)) = (
        e.plpgsql_body(),
        e.plpgsql_written_cursor_arguments(argquery),
    ) else {
        emit_built_cursor_arguments(e, argquery);
        e.token(TokenKind::R_PAREN);
        return;
    };
    let text = |range: TextRange| {
        body.value()
            .get(std::ops::Range::<usize>::from(range))
            .unwrap_or_default()
    };
    let named = arguments.iter().any(|argument| argument.name.is_some());
    let sql = argquery.sql();
    // The value of each parameter, where the list parses as one entry for each.
    let values = match &sql {
        PLpgSqlExprSql::Select(select) => select.select_list().filter(|targets| {
            targets.len() == arguments.len()
                && targets.iter().all(|target| target.name.is_empty() != named)
        }),
        _ => None,
    };
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
        }
        if let Some((name, operator)) = argument.name {
            emit_plpgsql_name(e, &Identifier::new(text(name)).name());
            e.space();
            e.token(TokenKind::IDENT(text(operator).to_string()));
            e.space();
        }
        let value = values
            .as_ref()
            .and_then(|values| values.get(argument.parameter)?.val.as_deref());
        match value {
            Some(value) => emit_node(e, value),
            None => emit_verbatim(e, text(argument.value)),
        }
    }
    e.token(TokenKind::R_PAREN);
}

/// Emits the arguments that PL/pgSQL builds `argquery` of, where they weren't found in the body:
/// `a, b` or `k := a` in the order of the cursor's parameters, or the list as PL/pgSQL keeps it
/// if it doesn't parse, which compiles to the same query where each of its arguments parses
/// alone, and else leaves the body as written.
fn emit_built_cursor_arguments(e: &mut EventEmitter, argquery: &PLpgSqlExpr) {
    let PLpgSqlExprSql::Select(select) = argquery.sql() else {
        emit_verbatim(e, &argquery.query);
        return;
    };
    for (index, target) in select.target_list.iter().enumerate() {
        let Some(NodeEnum::ResTarget(target)) = &target.node else {
            debug_assert!(false, "a select list holds targets");
            continue;
        };
        if index > 0 {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
        }
        if !target.name.is_empty() {
            emit_plpgsql_name(e, &target.name);
            e.space();
            e.token(TokenKind::IDENT(":=".to_string()));
            e.space();
        }
        match &target.val {
            Some(value) => emit_node(e, value),
            None => debug_assert!(false, "a cursor argument has a value"),
        }
    }
}
