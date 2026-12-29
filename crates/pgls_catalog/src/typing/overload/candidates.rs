//! Which overloads a call can see, with their argument types expanded for the call. Port of
//! [`FuncnameGetCandidates`] and [`OpernameGetCandidates`].
//!
//! [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1192
//! [`OpernameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1888

use std::sync::Arc;

use super::Candidate;
use crate::typing::TypeId;
use crate::{FunctionInfo, OperatorInfo, OperatorKind};

/// Port of [`FuncnameGetCandidates`] for a call with `nargs` arguments, the last `names.len()`
/// of which are named: expands variadic and default arguments, and hides functions with the same
/// arguments later in the search path. Returns `None` when a candidate can't be evaluated.
///
/// With `expand_variadic` unset, as for a call that marks its last argument `VARIADIC`, the
/// variadic parameter takes the array itself. With `include_out_arguments` set, as for `CALL`,
/// the output arguments of functions are matched too, see [`FunctionSignature::call_arguments`].
///
/// [`FunctionSignature::call_arguments`]: crate::FunctionSignature::call_arguments
///
/// [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1192
pub(super) fn expand_candidates(
    functions: Vec<Arc<FunctionInfo>>,
    nargs: usize,
    names: &[String],
    expand_variadic: bool,
    include_out_arguments: bool,
) -> Option<Vec<Candidate<Arc<FunctionInfo>>>> {
    // Candidates, and whether each expands variadic arguments.
    let mut expanded: Vec<(Candidate<Arc<FunctionInfo>>, bool)> = Vec::new();
    for function in functions {
        let signature = function.signature.as_ref()?;
        let arguments = signature.call_arguments(include_out_arguments);
        let params = arguments
            .iter()
            .map(|arg| arg.ty.clone())
            .collect::<Option<Vec<_>>>()?;
        let pronargs = params.len();
        let defaults = signature.input_defaults;
        let use_defaults = pronargs > nargs;
        if use_defaults && nargs + defaults < pronargs {
            continue;
        }

        let mut variadic = false;
        let full: Vec<TypeId> = if names.is_empty() {
            variadic = expand_variadic && pronargs <= nargs && signature.variadic_element.is_some();
            if pronargs != nargs && !variadic && !use_defaults {
                continue;
            }
            if variadic {
                let element = signature.variadic_element.clone()?;
                // A variadic function has the variadic parameter last.
                let Some(fixed) = pronargs
                    .checked_sub(1)
                    .and_then(|fixed| params.get(..fixed))
                else {
                    continue;
                };
                let mut full = fixed.to_vec();
                full.resize(nargs, element);
                full
            } else {
                params.clone()
            }
        } else {
            // Named arguments can't match the expanded variadic arguments.
            if expand_variadic && signature.variadic_element.is_some() {
                continue;
            }
            if pronargs != nargs && !use_defaults {
                continue;
            }
            let names_of: Vec<Option<&str>> =
                arguments.iter().map(|arg| arg.name.as_deref()).collect();
            let Some(order) = match_named_call(&names_of, nargs, names, defaults) else {
                continue;
            };
            let Some(full) = order
                .iter()
                .map(|&position| params.get(position).cloned())
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            full
        };

        let Some(args) = full.get(..nargs) else {
            continue;
        };
        let candidate = Candidate {
            item: function,
            args: args.to_vec(),
            ambiguous: false,
        };
        // Candidates with the same types for the call's arguments: one earlier in the search
        // path hides the later one. In the same schema, a non-variadic candidate beats one that
        // expands variadic arguments; otherwise the call is ambiguous.
        if let Some(index) = expanded
            .iter()
            .position(|(previous, _)| previous.args == candidate.args)
            && let Some((previous, previous_variadic)) = expanded.get_mut(index)
        {
            if previous.item.schema != candidate.item.schema || (variadic && !*previous_variadic) {
                continue;
            }
            if !variadic && *previous_variadic {
                expanded.remove(index);
            } else {
                previous.ambiguous = true;
                continue;
            }
        }
        expanded.push((candidate, variadic));
    }
    Some(
        expanded
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect(),
    )
}

/// Maps the call's arguments to parameter positions, followed by the positions of the
/// parameters filled in from defaults. Port of [`MatchNamedCall`].
///
/// [`MatchNamedCall`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1585
pub(super) fn match_named_call(
    params: &[Option<&str>],
    nargs: usize,
    names: &[String],
    defaults: usize,
) -> Option<Vec<usize>> {
    let pronargs = params.len();
    if params.iter().all(Option::is_none) {
        return None;
    }
    let positional = nargs - names.len();
    if positional > pronargs {
        return None;
    }
    let mut given = vec![false; pronargs];
    let mut order: Vec<usize> = (0..positional).collect();
    given.get_mut(..positional)?.fill(true);
    for name in names {
        let position = params
            .iter()
            .position(|param| *param == Some(name.as_str()))?;
        let given = given.get_mut(position)?;
        if *given {
            return None;
        }
        *given = true;
        order.push(position);
    }
    let first_default = pronargs - defaults.min(pronargs);
    for (position, given) in given.iter().enumerate().skip(positional) {
        if !given {
            if position < first_default {
                return None;
            }
            order.push(position);
        }
    }
    Some(order)
}

/// Port of [`OpernameGetCandidates`]: an operator hides operators with the same
/// argument types later in the search path. `operators` come in search path order. `None` when
/// an operator's argument types are unknown.
///
/// [`OpernameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1888
// Its only caller is `select_operator`, on the path of every operator expression. Without the
// hint, the compiler stopped inlining it there once function candidates were shared, and
// `check` ran about 1% more instructions on files of operator expressions.
#[inline]
pub(super) fn visible_operators(
    operators: Vec<OperatorInfo>,
    kind: OperatorKind,
) -> Option<Vec<Candidate<OperatorInfo>>> {
    let mut visible: Vec<Candidate<OperatorInfo>> = Vec::new();
    for operator in operators {
        let args = match kind {
            OperatorKind::Infix => vec![operator.left.clone(), operator.right.clone()],
            OperatorKind::Prefix => vec![operator.right.clone()],
        };
        let args = args.into_iter().collect::<Option<Vec<_>>>()?;
        if visible.iter().any(|seen| seen.args == args) {
            continue;
        }
        visible.push(Candidate {
            item: operator,
            args,
            ambiguous: false,
        });
    }
    Some(visible)
}
