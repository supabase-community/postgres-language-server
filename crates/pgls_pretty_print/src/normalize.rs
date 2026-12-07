//! AST normalization for semantic comparison.
//!
//! This module provides functions to normalize ASTs so that semantically equivalent
//! but syntactically different forms compare as equal. This is used during beta
//! to verify that formatting preserves semantics.
//!
//! The normalization functions handle cases like:
//! - Clearing location fields (which differ between original and reparsed ASTs)
//! - Flattening nested structures that can be represented multiple ways
//! - Normalizing equivalent forms (e.g., CROSS JOIN vs INNER JOIN ON TRUE)
//! - Converting internal representations to their emitted forms

use pgls_query::protobuf::{
    PLpgSqlExpr, PLpgSqlFunction, PLpgSqlStmt, PLpgSqlStmtBlock, SelectStmt, p_lpg_sql_datum,
    p_lpg_sql_stmt,
};
use pgls_query::{NodeEnum, NodeMut, PLpgSqlExprSql};

use crate::nodes::clauses::function_options::function_option_order;

/// Normalize an AST for semantic comparison.
///
/// Applies all normalization functions to handle differences between
/// the original AST and the AST of reparsed formatted output.
pub fn normalize_ast(node: &mut NodeEnum) {
    clear_location(node);
    normalize_bool_expr_associativity(node);
    normalize_foreign_table_partbound(node);
    normalize_function_options(node);
}

/// Flatten nested boolean expressions which PostgreSQL represents differently
/// depending on redundant parentheses.
///
/// Only same-operator AND and OR expressions are associative. NOT and mixed
/// AND/OR expressions retain their original tree shape because parentheses
/// affect their semantics.
fn normalize_bool_expr_associativity(node: &mut NodeEnum) {
    let bool_exprs = node
        .iter_mut()
        .filter_map(|node| match node {
            NodeMut::BoolExpr(bool_expr) => Some(bool_expr),
            _ => None,
        })
        .collect::<Vec<_>>();

    // Process descendants first. Flattening a parent moves its child nodes, so
    // child pointers must not be used after their parent has been normalized.
    for bool_expr in bool_exprs.into_iter().rev() {
        unsafe {
            flatten_bool_expr_args(&mut *bool_expr);
        }
    }
}

fn flatten_bool_expr_args(bool_expr: &mut pgls_query::protobuf::BoolExpr) {
    use pgls_query::protobuf::BoolExprType;

    if !matches!(
        BoolExprType::try_from(bool_expr.boolop),
        Ok(BoolExprType::AndExpr | BoolExprType::OrExpr)
    ) {
        return;
    }

    let boolop = bool_expr.boolop;
    let mut flattened = Vec::with_capacity(bool_expr.args.len());

    for mut arg in std::mem::take(&mut bool_expr.args) {
        let nested_args = match arg.node.as_mut() {
            Some(NodeEnum::BoolExpr(nested)) if nested.boolop == boolop => {
                Some(std::mem::take(&mut nested.args))
            }
            _ => None,
        };

        if let Some(mut nested_args) = nested_args {
            flattened.append(&mut nested_args);
        } else {
            flattened.push(arg);
        }
    }

    bool_expr.args = flattened;
}

/// Clear location fields in AST nodes.
///
/// Location fields record the byte offset in the original source,
/// which will differ between the original and reparsed AST.
fn clear_location(node: &mut NodeEnum) {
    // The walk yields a node before its descendants and keeps pointers to them. Rewrite the nodes
    // after the walk and descendants first, so that a write through a node to its children, e.g.
    // in `DefineStmt` or `JoinExpr`, doesn't invalidate a pointer that is still used.
    let nodes = node.iter_mut().collect::<Vec<_>>();

    // SAFETY: The iterator provides mutable access to AST node fields
    unsafe {
        nodes.into_iter().rev().for_each(|n| match n {
            NodeMut::ColumnRef(n) => {
                (*n).location = 0;
            }
            NodeMut::WithClause(n) => {
                (*n).location = 0;
            }
            NodeMut::ParamRef(n) => {
                (*n).location = 0;
            }
            NodeMut::AExpr(n) => {
                (*n).location = 0;
                (*n).rexpr_list_start = 0;
                (*n).rexpr_list_end = 0;
            }
            NodeMut::JoinExpr(n) => {
                (*n).rtindex = 0;
                // Lives in the generic pass so that no parent node kind can hide a join from it:
                // the printer spells a CROSS JOIN as INNER JOIN ON TRUE, and both must compare equal.
                if (*n).jointype == pgls_query::protobuf::JoinType::JoinInner as i32 {
                    let is_true_qual = (*n)
                        .quals
                        .as_ref()
                        .and_then(|q| q.node.as_ref())
                        .map(|node| {
                            matches!(
                                node,
                                NodeEnum::AConst(c)
                                    if matches!(c.val.as_ref(), Some(pgls_query::protobuf::a_const::Val::Boolval(b)) if b.boolval)
                            )
                        })
                        .unwrap_or(false);
                    if is_true_qual {
                        (*n).quals = None;
                    }
                }
            }
            NodeMut::TypeCast(n) => {
                (*n).location = 0;
            }
            NodeMut::CollateClause(n) => {
                (*n).location = 0;
            }
            NodeMut::FuncCall(n) => {
                (*n).location = 0;
                // SQL-standard syntax the printer does not know is written as a call to the same
                // `pg_catalog` function, which only differs in this flag.
                (*n).funcformat = pgls_query::protobuf::CoercionForm::CoerceExplicitCall.into();
            }
            NodeMut::NamedArgExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::SetToDefault(n) => {
                (*n).location = 0;
            }
            NodeMut::AArrayExpr(n) => {
                (*n).location = 0;
                (*n).list_start = 0;
                (*n).list_end = 0;
            }
            NodeMut::ResTarget(n) => {
                (*n).location = 0;
            }
            NodeMut::SortBy(n) => {
                (*n).location = 0;
            }
            NodeMut::CoalesceExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::WindowDef(n) => {
                (*n).location = 0;
            }
            NodeMut::PartitionSpec(n) => {
                (*n).location = 0;
            }
            NodeMut::PartitionElem(n) => {
                (*n).location = 0;
            }
            NodeMut::PartitionBoundSpec(n) => {
                (*n).location = 0;
            }
            NodeMut::SqlvalueFunction(n) => {
                (*n).location = 0;
            }
            NodeMut::ColumnDef(n) => {
                (*n).location = 0;
            }
            NodeMut::VariableSetStmt(n) => {
                (*n).location = 0;
                // Only set by some spellings, e.g. `SET TIME ZONE` but not `SET timezone`, for
                // query jumbling.
                (*n).jumble_args = false;
            }
            NodeMut::FunctionParameter(n) => {
                (*n).location = 0;
            }
            NodeMut::ReturningOption(n) => {
                (*n).location = 0;
            }
            NodeMut::NotifyStmt(n) => {
                (*n).payload_location = 0;
            }
            NodeMut::CreateSubscriptionStmt(n) => {
                (*n).conninfo_location = 0;
            }
            NodeMut::AlterSubscriptionStmt(n) => {
                (*n).conninfo_location = 0;
            }
            NodeMut::DefElem(n) => {
                (*n).location = 0;
                (*n).arg_location = 0;
                // Normalize defname to lowercase for case-insensitive options
                (*n).defname = (*n).defname.to_lowercase();
            }
            NodeMut::DeclareCursorStmt(n) => {
                // Mask out internal optimization flags (CURSOR_OPT_PARALLEL_OK = 0x100 etc.)
                // Keep only syntax-affecting flags: BINARY, SCROLL, NO_SCROLL, INSENSITIVE, ASENSITIVE, HOLD
                const CURSOR_SYNTAX_MASK: i32 = 0x3F; // First 6 bits
                (*n).options &= CURSOR_SYNTAX_MASK;
            }
            NodeMut::XmlSerialize(n) => {
                (*n).location = 0;
            }
            NodeMut::JsonArrayConstructor(n) => {
                (*n).location = 0;
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
            }
            NodeMut::JsonObjectConstructor(n) => {
                (*n).location = 0;
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
            }
            NodeMut::JsonAggConstructor(n) => {
                (*n).location = 0;
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
            }
            NodeMut::JsonArrayQueryConstructor(n) => {
                (*n).location = 0;
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
                if let Some(format) = (*n).format.as_mut() {
                    format.location = 0;
                }
            }
            NodeMut::JsonIsPredicate(n) => {
                (*n).location = 0;
                if let Some(format) = (*n).format.as_mut() {
                    format.location = 0;
                }
            }
            NodeMut::JsonFuncExpr(n) => {
                (*n).location = 0;
                // Normalize locations for behaviors
                if let Some(on_error) = (*n).on_error.as_mut() {
                    on_error.location = 0;
                }
                if let Some(on_empty) = (*n).on_empty.as_mut() {
                    on_empty.location = 0;
                }
                // Normalize output.returning.format.location
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
                // Normalize wrapper: JswUnspec (1) and JswNone (2) are semantically equivalent
                // When no wrapper clause is specified, PostgreSQL defaults to WITHOUT WRAPPER
                if (*n).wrapper == 1 {
                    (*n).wrapper = 2;
                }
            }
            NodeMut::JsonTable(n) => {
                (*n).location = 0;
                if let Some(context) = (*n).context_item.as_mut()
                    && let Some(format) = context.format.as_mut()
                {
                    format.location = 0;
                }

                for column in &mut (*n).columns {
                    if let Some(NodeEnum::JsonTableColumn(col)) = column.node.as_mut() {
                        col.location = 0;
                        if let Some(format) = col.format.as_mut() {
                            format.location = 0;
                        }
                    }
                }
            }
            NodeMut::JsonTableColumn(n) => {
                (*n).location = 0;
                if let Some(format) = (*n).format.as_mut() {
                    format.location = 0;
                }
            }
            NodeMut::JsonTablePathSpec(n) => {
                (*n).location = 0;
                (*n).name_location = 0;
            }
            NodeMut::JsonValueExpr(n) => {
                if let Some(format) = (*n).format.as_mut() {
                    format.location = 0;
                }
            }
            NodeMut::OnConflictClause(n) => {
                (*n).location = 0;
                if let Some(infer) = (*n).infer.as_mut() {
                    infer.location = 0;
                }
            }
            NodeMut::InferClause(n) => {
                (*n).location = 0;
            }
            NodeMut::TypeName(n) => {
                (*n).location = 0;
            }
            NodeMut::JsonBehavior(n) => {
                (*n).location = 0;
            }
            NodeMut::AConst(n) => {
                (*n).location = 0;
                // NOTE: We do NOT lowercase string values here - they are case-sensitive!
                // Only specific contexts (like SET statements) are case-insensitive,
                // and those should be handled in context-specific normalization.
            }
            NodeMut::RangeVar(n) => {
                (*n).location = 0;
            }
            NodeMut::RoleSpec(n) => {
                (*n).location = 0;
            }
            NodeMut::RangeTableFunc(n) => {
                (*n).location = 0;
            }
            NodeMut::RangeTableFuncCol(n) => {
                (*n).location = 0;
            }
            NodeMut::RangeTableSample(n) => {
                (*n).location = 0;
            }
            NodeMut::RowExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::BoolExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::GroupingFunc(n) => {
                (*n).location = 0;
            }
            NodeMut::GroupingSet(n) => {
                (*n).location = 0;
            }
            NodeMut::CommonTableExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::CtesearchClause(n) => {
                (*n).location = 0;
            }
            NodeMut::CtecycleClause(n) => {
                (*n).location = 0;
            }
            NodeMut::MergeSupportFunc(n) => {
                (*n).location = 0;
            }
            NodeMut::SubLink(n) => {
                (*n).location = 0;
            }
            NodeMut::NullTest(n) => {
                (*n).location = 0;
            }
            NodeMut::BooleanTest(n) => {
                (*n).location = 0;
            }
            NodeMut::MinMaxExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::Constraint(n) => {
                (*n).location = 0;
                // Normalize pg_default indexspace to empty (default tablespace)
                if (*n).indexspace == "pg_default" {
                    (*n).indexspace = String::new();
                }
            }
            NodeMut::CaseWhen(n) => {
                (*n).location = 0;
            }
            NodeMut::CaseExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::TransactionStmt(n) => {
                (*n).location = 0;
            }
            NodeMut::JsonParseExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::JsonScalarExpr(n) => {
                (*n).location = 0;
            }
            NodeMut::JsonSerializeExpr(n) => {
                (*n).location = 0;
                if let Some(output) = (*n).output.as_mut()
                    && let Some(returning) = output.returning.as_mut()
                    && let Some(format) = returning.format.as_mut()
                {
                    format.location = 0;
                }
            }
            NodeMut::CopyStmt(n) => {
                // Normalize boolean options in COPY statement options
                for opt in (*n).options.iter_mut() {
                    if let Some(NodeEnum::DefElem(def)) = opt.node.as_mut() {
                        def.location = 0;
                        // Normalize boolean true to None for COPY options
                        let should_clear = def
                            .arg
                            .as_ref()
                            .and_then(|arg| arg.node.as_ref())
                            .map(|node| matches!(node, NodeEnum::Boolean(b) if b.boolval))
                            .unwrap_or(false);
                        if should_clear {
                            def.arg = None;
                        }
                    }
                }
            }
            NodeMut::DefineStmt(n) => {
                // Normalize the Integer flag in args for ordered-set aggregates
                // The integer indicates the number of direct arguments, but this may differ
                // between syntactic forms (positive value vs -1)
                // Normalize all to 0 to ignore this difference
                for arg in (*n).args.iter_mut() {
                    if let Some(NodeEnum::Integer(int)) = arg.node.as_mut() {
                        int.ival = 0;
                    }
                }
            }
            NodeMut::IndexElem(n) => {
                // Normalize DefElem args in opclassopts from TypeName to String
                for opt in (*n).opclassopts.iter_mut() {
                    if let Some(NodeEnum::DefElem(def)) = opt.node.as_mut() {
                        def.location = 0;
                        // Normalize TypeName to String
                        if let Some(ref mut arg) = def.arg
                            && let Some(NodeEnum::TypeName(tn)) = arg.node.as_mut()
                            && tn.names.len() == 1
                            && tn.typmods.is_empty()
                            && tn.array_bounds.is_empty()
                            && !tn.setof
                            && !tn.pct_type
                            && let Some(first) = tn.names.first()
                        {
                            arg.node = first.node.clone();
                        }
                    }
                }
            }
            NodeMut::DeallocateStmt(n) => {
                (*n).location = 0;
            }
            NodeMut::PublicationObjSpec(n) => {
                (*n).location = 0;
                // Normalize TABLES IN SCHEMA CURRENT_SCHEMA to TABLES IN CURRENT_SCHEMA
                // The latter parses as PublicationobjTablesInCurSchema (3) with empty name,
                // while the former parses as PublicationobjTablesInSchema (2) with name "CURRENT_SCHEMA"
                if (*n).pubobjtype == 2 && (*n).name.eq_ignore_ascii_case("CURRENT_SCHEMA") {
                    (*n).pubobjtype = 3;
                    (*n).name.clear();
                }
            }
            NodeMut::XmlExpr(n) => {
                (*n).location = 0;
            }
            _ => {}
        });
    }
}

/// Normalize CreateForeignTableStmt partbound.
///
/// When partbound is None but inh_relations is non-empty, set a default partition bound.
/// Also clear table_elts for partitions since they inherit from parent.
fn normalize_foreign_table_partbound(node: &mut NodeEnum) {
    if let NodeEnum::CreateForeignTableStmt(stmt) = node
        && let Some(ref mut base) = stmt.base_stmt
    {
        // If we have partition inheritance
        if !base.inh_relations.is_empty() {
            // Add a default partbound if missing
            if base.partbound.is_none() {
                base.partbound = Some(pgls_query::protobuf::PartitionBoundSpec {
                    strategy: String::new(),
                    is_default: true,
                    modulus: 0,
                    remainder: 0,
                    listdatums: vec![],
                    lowerdatums: vec![],
                    upperdatums: vec![],
                    location: 0,
                });
            }
            // Clear table_elts since partition columns come from parent
            base.table_elts.clear();
        }
    }
}

/// Sort function options according to Postgres's canonical order.
fn sort_function_options(options: &mut [pgls_query::protobuf::Node]) {
    options.sort_by_key(|node| {
        if let Some(NodeEnum::DefElem(def_elem)) = &node.node {
            function_option_order(&def_elem.defname)
        } else {
            100 // Non-DefElem nodes go last
        }
    });
}

/// Sorts function options to the canonical order the printer writes them in.
fn normalize_function_options(node: &mut NodeEnum) {
    match node {
        NodeEnum::CreateFunctionStmt(stmt) => sort_function_options(&mut stmt.options),
        NodeEnum::AlterFunctionStmt(stmt) => sort_function_options(&mut stmt.actions),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_clears_location() {
        let mut node = NodeEnum::ColumnRef(pgls_query::protobuf::ColumnRef {
            fields: vec![],
            location: 42,
        });
        normalize_ast(&mut node);
        if let NodeEnum::ColumnRef(col) = node {
            assert_eq!(col.location, 0);
        } else {
            panic!("Expected ColumnRef");
        }
    }

    /// The arms that rewrite a node's children, which the walk also visits. Hand-built, so that
    /// it runs under Miri, which can't call libpg_query.
    #[test]
    fn test_normalize_rewrites_children() {
        use pgls_query::protobuf::{
            Boolean, CopyStmt, DefElem, DefineStmt, IndexElem, Integer, JsonFormat,
            JsonIsPredicate, Node, String, TypeName,
        };

        let node = |node| Node { node: Some(node) };

        let mut define = NodeEnum::DefineStmt(DefineStmt {
            args: vec![node(NodeEnum::Integer(Integer { ival: 1 }))],
            ..Default::default()
        });
        normalize_ast(&mut define);
        let NodeEnum::DefineStmt(define) = define else {
            panic!("Expected DefineStmt");
        };
        assert_eq!(
            define.args,
            vec![node(NodeEnum::Integer(Integer { ival: 0 }))]
        );

        let mut index = NodeEnum::IndexElem(Box::new(IndexElem {
            opclassopts: vec![node(NodeEnum::DefElem(Box::new(DefElem {
                arg: Some(Box::new(node(NodeEnum::TypeName(TypeName {
                    names: vec![node(NodeEnum::String(String { sval: "x".into() }))],
                    ..Default::default()
                })))),
                location: 7,
                ..Default::default()
            })))],
            ..Default::default()
        }));
        normalize_ast(&mut index);
        let NodeEnum::IndexElem(index) = index else {
            panic!("Expected IndexElem");
        };
        let Some(NodeEnum::DefElem(def)) = &index.opclassopts[0].node else {
            panic!("Expected DefElem");
        };
        assert_eq!(def.location, 0);
        assert_eq!(
            def.arg.as_deref(),
            Some(&node(NodeEnum::String(String { sval: "x".into() })))
        );

        let mut copy = NodeEnum::CopyStmt(Box::new(CopyStmt {
            options: vec![node(NodeEnum::DefElem(Box::new(DefElem {
                arg: Some(Box::new(node(NodeEnum::Boolean(Boolean { boolval: true })))),
                location: 7,
                ..Default::default()
            })))],
            ..Default::default()
        }));
        normalize_ast(&mut copy);
        let NodeEnum::CopyStmt(copy) = copy else {
            panic!("Expected CopyStmt");
        };
        let Some(NodeEnum::DefElem(def)) = &copy.options[0].node else {
            panic!("Expected DefElem");
        };
        assert_eq!((def.location, def.arg.is_none()), (0, true));

        let mut predicate = NodeEnum::JsonIsPredicate(Box::new(JsonIsPredicate {
            format: Some(JsonFormat {
                location: 7,
                ..Default::default()
            }),
            location: 7,
            ..Default::default()
        }));
        normalize_ast(&mut predicate);
        let NodeEnum::JsonIsPredicate(predicate) = predicate else {
            panic!("Expected JsonIsPredicate");
        };
        assert_eq!(predicate.format.map(|format| format.location), Some(0));
    }
}

/// A PL/pgSQL function as the round trip of a formatted body compares it: without the lines of its
/// statements and variables, and with its expressions, in the order of
/// [`PLpgSqlFunction::expressions`], as their normalized SQL.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NormalizedPlpgsqlFunction {
    function: PLpgSqlFunction,
    expressions: Vec<NormalizedPlpgsqlExpr>,
}

/// The SQL of a PL/pgSQL expression as the round trip compares it, see [`PLpgSqlExpr::sql`]: its
/// tree normalized like [`normalize_ast`], or its text as written.
#[derive(Debug, Clone, PartialEq)]
enum NormalizedPlpgsqlExpr {
    Statement(NodeEnum),
    Select(NodeEnum),
    Assignment { target: String, value: NodeEnum },
    Written(String),
}

/// Normalizes a PL/pgSQL function for the round trip of a formatted body, see
/// [`NormalizedPlpgsqlFunction`].
pub(crate) fn normalize_plpgsql_function(function: &PLpgSqlFunction) -> NormalizedPlpgsqlFunction {
    let expressions = function.expressions().map(normalize_plpgsql_expr).collect();
    let mut function = function.clone();
    strip_plpgsql_function(&mut function);
    NormalizedPlpgsqlFunction {
        function,
        expressions,
    }
}

fn normalize_plpgsql_expr(expr: &PLpgSqlExpr) -> NormalizedPlpgsqlExpr {
    let normalized_select = |select: Box<SelectStmt>| {
        let mut select = NodeEnum::SelectStmt(select);
        normalize_ast(&mut select);
        select
    };
    match expr.sql() {
        PLpgSqlExprSql::Statement(mut statement) => {
            normalize_ast(&mut statement);
            NormalizedPlpgsqlExpr::Statement(*statement)
        }
        PLpgSqlExprSql::Select(select) => NormalizedPlpgsqlExpr::Select(normalized_select(select)),
        PLpgSqlExprSql::Assignment { target, value } => NormalizedPlpgsqlExpr::Assignment {
            target: target.to_string(),
            value: normalized_select(value),
        },
        PLpgSqlExprSql::Written(text) => NormalizedPlpgsqlExpr::Written(text.to_string()),
    }
}

fn strip_plpgsql_function(function: &mut PLpgSqlFunction) {
    for datum in &mut function.datums {
        match &mut datum.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => {
                var.lineno = 0;
                clear_plpgsql_query(&mut var.default_val);
                clear_plpgsql_query(&mut var.cursor_explicit_expr);
            }
            Some(p_lpg_sql_datum::Node::Row(row)) => {
                row.lineno = 0;
                clear_plpgsql_query(&mut row.default_val);
            }
            Some(p_lpg_sql_datum::Node::Rec(rec)) => {
                rec.lineno = 0;
                clear_plpgsql_query(&mut rec.default_val);
            }
            Some(p_lpg_sql_datum::Node::Recfield(_)) | None => {}
        }
    }
    let mut stack = Vec::new();
    if let Some(action) = &mut function.action {
        strip_plpgsql_block(action, &mut stack);
    }
    while let Some(stmt) = stack.pop() {
        strip_plpgsql_stmt(stmt, &mut stack);
    }
}

fn strip_plpgsql_block<'a>(block: &'a mut PLpgSqlStmtBlock, stack: &mut Vec<&'a mut PLpgSqlStmt>) {
    block.lineno = 0;
    block.stmtid = 0;
    stack.extend(&mut block.body);
    if let Some(exceptions) = &mut block.exceptions {
        for handler in &mut exceptions.exc_list {
            handler.lineno = 0;
            stack.extend(&mut handler.action);
        }
    }
}

/// Strips a statement and pushes the statements nested in it.
fn strip_plpgsql_stmt<'a>(stmt: &'a mut PLpgSqlStmt, stack: &mut Vec<&'a mut PLpgSqlStmt>) {
    macro_rules! position {
        ($stmt:expr) => {{
            $stmt.lineno = 0;
            $stmt.stmtid = 0;
        }};
    }
    let Some(node) = &mut stmt.node else {
        return;
    };
    match node {
        p_lpg_sql_stmt::Node::StmtBlock(block) => strip_plpgsql_block(block, stack),
        p_lpg_sql_stmt::Node::StmtAssign(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtIf(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.cond);
            stack.extend(&mut stmt.then_body);
            for elsif in &mut stmt.elsif_list {
                elsif.lineno = 0;
                clear_plpgsql_query(&mut elsif.cond);
                stack.extend(&mut elsif.stmts);
            }
            stack.extend(&mut stmt.else_body);
        }
        p_lpg_sql_stmt::Node::StmtCase(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.t_expr);
            for when in &mut stmt.case_when_list {
                when.lineno = 0;
                clear_plpgsql_query(&mut when.expr);
                stack.extend(&mut when.stmts);
            }
            stack.extend(&mut stmt.else_stmts);
        }
        p_lpg_sql_stmt::Node::StmtLoop(stmt) => {
            position!(stmt);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtWhile(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.cond);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtFori(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.lower);
            clear_plpgsql_query(&mut stmt.upper);
            clear_plpgsql_query(&mut stmt.step);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtFors(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.query);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtForc(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.argquery);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtForeachA(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtDynfors(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.query);
            clear_plpgsql_queries(&mut stmt.params);
            stack.extend(&mut stmt.body);
        }
        p_lpg_sql_stmt::Node::StmtExit(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.cond);
        }
        p_lpg_sql_stmt::Node::StmtReturn(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtReturnNext(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtReturnQuery(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.query);
            clear_plpgsql_query(&mut stmt.dynquery);
            clear_plpgsql_queries(&mut stmt.params);
        }
        p_lpg_sql_stmt::Node::StmtRaise(stmt) => {
            position!(stmt);
            clear_plpgsql_queries(&mut stmt.params);
            for option in &mut stmt.options {
                clear_plpgsql_query(&mut option.expr);
            }
        }
        p_lpg_sql_stmt::Node::StmtAssert(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.cond);
            clear_plpgsql_query(&mut stmt.message);
        }
        p_lpg_sql_stmt::Node::StmtExecsql(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.sqlstmt);
        }
        p_lpg_sql_stmt::Node::StmtDynexecute(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.query);
            clear_plpgsql_queries(&mut stmt.params);
        }
        p_lpg_sql_stmt::Node::StmtGetdiag(stmt) => position!(stmt),
        p_lpg_sql_stmt::Node::StmtOpen(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.argquery);
            clear_plpgsql_query(&mut stmt.query);
            clear_plpgsql_query(&mut stmt.dynquery);
            clear_plpgsql_queries(&mut stmt.params);
        }
        p_lpg_sql_stmt::Node::StmtFetch(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtClose(stmt) => position!(stmt),
        p_lpg_sql_stmt::Node::StmtPerform(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtCall(stmt) => {
            position!(stmt);
            clear_plpgsql_query(&mut stmt.expr);
        }
        p_lpg_sql_stmt::Node::StmtCommit(stmt) => position!(stmt),
        p_lpg_sql_stmt::Node::StmtRollback(stmt) => position!(stmt),
    }
}

fn clear_plpgsql_query(expr: &mut Option<PLpgSqlExpr>) {
    if let Some(expr) = expr {
        expr.query.clear();
    }
}

fn clear_plpgsql_queries(exprs: &mut [PLpgSqlExpr]) {
    for expr in exprs {
        expr.query.clear();
    }
}
