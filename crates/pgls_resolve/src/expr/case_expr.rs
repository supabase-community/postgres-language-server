use pgls_query::NodeEnum;

use super::infer_expr;
use crate::{
    resolver::Resolver,
    utils::{common_types, record_enum_operands, record_enum_values},
};
use pgls_catalog::{
    OperatorKind,
    typing::{Selection, Type, select_operator},
};

/// `CASE` is the common type of its results, which are coerced to it. Port of
/// [`transformCaseExpr`], which also compares the test value of a simple `CASE` with each `WHEN`
/// value using `=`.
///
/// [`transformCaseExpr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1642
pub(super) fn infer_case_expr(
    r: &mut Resolver<'_>,
    n: &pgls_query::protobuf::CaseExpr,
) -> Option<Type> {
    {
        let test = n.arg.as_deref().and_then(|x| x.node.as_ref());
        let test_type = test.and_then(|x| infer_expr(r, x));
        let mut results = Vec::new();
        for when in &n.args {
            let Some(NodeEnum::CaseWhen(when)) = when.node.as_ref() else {
                return None;
            };
            let when_expr = when.expr.as_deref().and_then(|x| x.node.as_ref());
            let when_type = when_expr.and_then(|x| infer_expr(r, x));
            if let (Some(left), Some(right)) = (test_type.as_ref(), when_type.as_ref()) {
                // Port of the `=` comparison `transformCaseExpr` builds with `make_op`; unknown
                // candidate metadata deliberately suppresses a finding:
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L1642
                let comparison = select_operator(
                    r.catalog,
                    None,
                    "=",
                    OperatorKind::Infix,
                    Some(left),
                    right,
                    r.search_path,
                );
                let failure = match comparison {
                    Selection::NoMatch => Some(crate::MatchFailure::NoMatch),
                    Selection::Ambiguous => Some(crate::MatchFailure::Ambiguous),
                    Selection::Match(comparison) => {
                        record_enum_operands(
                            r,
                            &comparison.operator,
                            (test, left),
                            (when_expr, right),
                        );
                        None
                    }
                    Selection::Unknown => None,
                };
                if let Some(failure) = failure {
                    r.report(
                        crate::FindingKind::OperatorMismatch {
                            operator: "=".to_owned(),
                            left: Some(left.clone()),
                            right: right.clone(),
                            failure,
                        },
                        when.location,
                    );
                }
            }
            let result = when.result.as_deref().and_then(|x| x.node.as_ref());
            results.push((result, result.and_then(|x| infer_expr(r, x))));
        }
        // Without ELSE, the result is NULL otherwise. The common type considers it first.
        let default = n.defresult.as_deref().and_then(|x| x.node.as_ref());
        let default_type = match default {
            Some(default) => infer_expr(r, default),
            None => Some(Type::UnknownLiteral),
        };
        results.insert(0, (default, default_type));
        let types = results
            .iter()
            .map(|(_, ty)| ty.clone())
            .collect::<Option<Vec<_>>>()?;
        let common = common_types(r, &types);
        record_enum_values(
            r,
            results.iter().map(|(result, _)| *result),
            common.as_ref(),
        );
        common
    }
}
