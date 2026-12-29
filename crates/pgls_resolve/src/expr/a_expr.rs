use pgls_query::{NameParts, QualifiedName};
use pgls_query::{NodeEnum, protobuf};

use super::infer_expr;
use crate::{
    resolver::Resolver,
    utils::{check_operator, named, record_enum_operands},
};
use pgls_catalog::{
    OperatorKind, TypeKind,
    typing::{Decision, Selection, Type, base_type, select_common_type, select_operator},
};

/// Operators, `IS DISTINCT FROM`, `= ANY`, `IN`, `BETWEEN`, `LIKE` and `NULLIF`, which
/// [`transformExprRecurse`] dispatches on the kind of the `A_Expr`.
///
/// [`transformExprRecurse`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L137
pub(super) fn infer_a_expr(r: &mut Resolver<'_>, n: &pgls_query::protobuf::AExpr) -> Option<Type> {
    {
        use protobuf::AExprKind as Kind;
        let lexpr = n.lexpr.as_deref().and_then(|x| x.node.as_ref());
        let rexpr = n.rexpr.as_deref().and_then(|x| x.node.as_ref());
        match Kind::try_from(n.kind).ok()? {
            // Port of `transformAExprDistinct`; scalar cases look up `=` like `make_distinct_op`:
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1031
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L3084
            Kind::AexprDistinct | Kind::AexprNotDistinct => {
                let left = n
                    .lexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let right = n
                    .rexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                if let (Some(left), Some(right)) = (left.as_ref(), right.as_ref())
                    && let Some(operator) = check_operator(r, "=", Some(left), right, n.location)
                {
                    record_enum_operands(r, &operator, (lexpr, left), (rexpr, right));
                }
                return named(r, "bool");
            }
            // Port of `transformAExprOpAny` and `transformAExprOpAll`; `make_scalar_array_op` uses
            // the array element type:
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1003
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_oper.c#L792
            Kind::AexprOpAny | Kind::AexprOpAll => {
                let left = n
                    .lexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let array = n
                    .rexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let element = match array {
                    Some(Type::UnknownLiteral) => Some(Type::UnknownLiteral),
                    Some(Type::Named(id)) => r
                        .catalog
                        .type_by_id(&id)
                        .found()
                        .and_then(|i| i.element.clone())
                        .map(Type::Named),
                    _ => None,
                };
                let (Some(left), Some(element)) = (left, element) else {
                    return named(r, "bool");
                };
                let op = NameParts::last(&n.name)?;
                // An unknown literal array, like `'{happy,sad}'`, becomes an array of the type
                // that the operator resolves its element to (`make_scalar_array_op`).
                if let Some(operator) = check_operator(r, op, Some(&left), &element, n.location) {
                    record_enum_operands(r, &operator, (lexpr, &left), (rexpr, &element));
                }
                return named(r, "bool");
            }
            // Port of `transformAExprIn`: try a common scalar type, then compare items one by one:
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1125
            Kind::AexprIn => {
                let left = n
                    .lexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let rhs = n.rexpr.as_deref().and_then(|x| x.node.as_ref());
                let items = match rhs {
                    Some(NodeEnum::List(list)) => list
                        .items
                        .iter()
                        .filter_map(|item| item.node.as_ref())
                        .collect::<Vec<_>>(),
                    Some(node) => vec![node],
                    None => Vec::new(),
                };
                let name = if NameParts::last(&n.name)? == "<>" {
                    "<>"
                } else {
                    "="
                };
                let types = items
                    .iter()
                    .map(|item| infer_expr(r, item))
                    .collect::<Vec<_>>();
                let (Some(left), Some(types)) =
                    (left.as_ref(), types.into_iter().collect::<Option<Vec<_>>>())
                else {
                    return named(r, "bool");
                };
                // Column references become `Var`s, which Postgres compares one by one. With more
                // than one other item, it tries a common type for them and the left side and
                // compares against an array of that type.
                let non_vars = items
                    .iter()
                    .zip(&types)
                    .filter(|(item, _)| !matches!(item, NodeEnum::ColumnRef(_)))
                    .map(|(_, ty)| ty.clone())
                    .collect::<Vec<_>>();
                if non_vars.len() > 1 {
                    let all = std::iter::once(left.clone())
                        .chain(non_vars)
                        .collect::<Vec<_>>();
                    match select_common_type(r.catalog, &all) {
                        Selection::Match(Type::Named(common)) => {
                            check_operator(
                                r,
                                name,
                                Some(left),
                                &Type::Named(common.clone()),
                                n.location,
                            );
                            for item in
                                std::iter::once(lexpr).chain(items.iter().copied().map(Some))
                            {
                                r.record_enum_literal(item, &common);
                            }
                            for (item, ty) in items.iter().zip(&types) {
                                if matches!(item, NodeEnum::ColumnRef(_)) {
                                    check_operator(r, name, Some(left), ty, n.location);
                                }
                            }
                            return named(r, "bool");
                        }
                        Selection::NoMatch | Selection::Ambiguous => {}
                        // A record common type also falls back; `unknown` is not modelled.
                        _ => return named(r, "bool"),
                    }
                }
                for (item, ty) in items.iter().zip(&types) {
                    if let Some(operator) = check_operator(r, name, Some(left), ty, n.location) {
                        record_enum_operands(r, &operator, (lexpr, left), (Some(item), ty));
                    }
                }
                return named(r, "bool");
            }
            Kind::AexprBetween
            | Kind::AexprNotBetween
            | Kind::AexprBetweenSym
            | Kind::AexprNotBetweenSym => {
                let left = n
                    .lexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let bounds = n.rexpr.as_deref().and_then(|x| x.node.as_ref());
                if let Some(NodeEnum::List(list)) = bounds
                    && let [low_item, high_item] = list.items.as_slice()
                {
                    let low = low_item.node.as_ref().and_then(|x| infer_expr(r, x));
                    let high = high_item.node.as_ref().and_then(|x| infer_expr(r, x));
                    if let (Some(left), Some(low), Some(high)) =
                        (left.as_ref(), low.as_ref(), high.as_ref())
                    {
                        // Port of `transformAExprBetween`:
                        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1294
                        let kind = Kind::try_from(n.kind).ok()?;
                        let (lower, upper) = match kind {
                            Kind::AexprNotBetween | Kind::AexprNotBetweenSym => ("<", ">"),
                            _ => (">=", "<="),
                        };
                        let low_expr = low_item.node.as_ref();
                        let high_expr = high_item.node.as_ref();
                        let mut comparisons =
                            vec![(lower, low_expr, low), (upper, high_expr, high)];
                        if matches!(kind, Kind::AexprBetweenSym | Kind::AexprNotBetweenSym) {
                            comparisons.extend([(lower, high_expr, high), (upper, low_expr, low)]);
                        }
                        for (operator, bound_expr, bound) in comparisons {
                            if let Some(operator) =
                                check_operator(r, operator, Some(left), bound, n.location)
                            {
                                record_enum_operands(
                                    r,
                                    &operator,
                                    (lexpr, left),
                                    (bound_expr, bound),
                                );
                            }
                        }
                    }
                }
                return named(r, "bool");
            }
            // Port of `transformAExprOp`. The parser names the operators: ~~, ~~*, !~~ and !~~* for
            // LIKE and ILIKE, and ~ and !~ for SIMILAR TO:
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L922
            Kind::AexprLike | Kind::AexprIlike | Kind::AexprSimilar => {
                let left = n
                    .lexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                let right = n
                    .rexpr
                    .as_deref()
                    .and_then(|x| x.node.as_ref())
                    .and_then(|x| infer_expr(r, x));
                if let (Some(left), Some(right)) = (left.as_ref(), right.as_ref()) {
                    let op = NameParts::last(&n.name)?;
                    check_operator(r, op, Some(left), right, n.location);
                }
                return named(r, "bool");
            }
            // Port of `transformAExprNullIf`, which selects `=` with `make_op`:
            // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1082
            Kind::AexprNullif => {
                let left = n
                    .lexpr
                    .as_deref()?
                    .node
                    .as_ref()
                    .and_then(|x| infer_expr(r, x))?;
                let right = n
                    .rexpr
                    .as_deref()?
                    .node
                    .as_ref()
                    .and_then(|x| infer_expr(r, x))?;
                let operator = check_operator(r, "=", Some(&left), &right, n.location)?;
                record_enum_operands(r, &operator, (lexpr, &left), (rexpr, &right));
                // The result is the first operand as `=` takes it, so `nullif(1, 2.5)` is numeric.
                // An operand of a pseudo-type keeps its type, but polymorphic types like `anyarray`
                // take a domain as its base type, unlike `record`.
                let declared = operator.left?;
                let info = r.catalog.type_by_id(&declared).found()?;
                return match (info.kind?, left) {
                    (TypeKind::Pseudo, Type::UnknownLiteral) => None,
                    (TypeKind::Pseudo, Type::Named(left)) if info.name != "record" => {
                        match base_type(r.catalog, &left) {
                            Decision::Known(base) => Some(Type::Named(base)),
                            Decision::Unknown => None,
                        }
                    }
                    (TypeKind::Pseudo, left) => Some(left),
                    _ => Some(Type::Named(declared)),
                };
            }
            _ => {}
        }
        let QualifiedName { schema, name, .. } = QualifiedName::of(&n.name)?;
        let right = infer_expr(r, n.rexpr.as_deref()?.node.as_ref()?)?;
        let (kind, left) = match n.lexpr.as_deref().and_then(|x| x.node.as_ref()) {
            Some(left) => (OperatorKind::Infix, Some(infer_expr(r, left)?)),
            None => (OperatorKind::Prefix, None),
        };
        let selection = select_operator(
            r.catalog,
            schema,
            name,
            kind,
            left.as_ref(),
            &right,
            r.search_path,
        );
        match selection {
            Selection::Match(o) => {
                r.record_operator(&o.operator, n.location);
                if let Some(left) = left.as_ref() {
                    record_enum_operands(r, &o.operator, (lexpr, left), (rexpr, &right));
                }
                o.result
            }
            Selection::NoMatch | Selection::Ambiguous => {
                let failure = if matches!(selection, Selection::NoMatch) {
                    crate::MatchFailure::NoMatch
                } else {
                    crate::MatchFailure::Ambiguous
                };
                let span = r.operator_span(n.location);
                r.report_with_span(
                    crate::FindingKind::OperatorMismatch {
                        operator: name.to_owned(),
                        left,
                        right,
                        failure,
                    },
                    span,
                );
                None
            }
            _ => None,
        }
    }
}
