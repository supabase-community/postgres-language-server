use crate::resolver::Resolver;
use pgls_catalog::typing::Type;

/// `$1` in the body of a SQL function is the type of its parameter. [`transformParamRef`]
/// asks the function's parameter hook for it. In the dynamic SQL of a PL/pgSQL function, `$n` is
/// the type of the n-th value of `USING`, see [`DynamicParam::type_in`].
///
/// [`transformParamRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L885
/// [`DynamicParam::type_in`]: crate::DynamicParam::type_in
pub(super) fn infer_param_ref(
    r: &mut Resolver<'_>,
    n: &pgls_query::protobuf::ParamRef,
) -> Option<Type> {
    let function = r.function?;
    let index = usize::try_from(n.number).ok()?.checked_sub(1)?;
    match function.params.get(index) {
        Some(param) => param.type_in(r.catalog, r.search_path),
        None => function
            .plpgsql
            .as_ref()?
            .dynamic_param(index)?
            .type_in(r.catalog, r.search_path),
    }
}
