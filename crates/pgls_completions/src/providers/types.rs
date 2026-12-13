use pgls_catalog::{Snapshot, TypeKind};
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, PossibleCompletionItem},
    providers::helper::{Qualifier, get_range_to_replace, with_schema_or_alias},
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

/// The types of the snapshot, as the type of a declaration of a PL/pgSQL body, qualified with
/// their schema outside of `pg_catalog` and `public`. Not arrays, whose element type is written
/// with `[]`, nor pseudo-types other than `record`, which a variable can't have
/// ([`plpgsql_build_variable`]).
///
/// Cost: O(types).
///
/// [`plpgsql_build_variable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1748
pub(crate) fn complete_types<'a>(
    ctx: &TreesitterContext<'a>,
    schema: &'a Snapshot,
    builder: &mut CompletionBuilder<'a>,
) {
    let types = schema.types.iter().filter(|ty| {
        !ty.is_array && (ty.typtype.get() != Some(TypeKind::Pseudo) || ty.name == "record")
    });
    for ty in types {
        let relevance = CompletionRelevanceData::Type(ty);
        let qualifier = (ty.schema != "pg_catalog").then_some(Qualifier::Schema(&ty.schema));

        builder.add_item(PossibleCompletionItem {
            label: ty.name.clone(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: ty.schema.clone(),
            kind: CompletionItemKind::Type,
            completion_text: Some(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                text: with_schema_or_alias(
                    ctx,
                    &ty.name,
                    qualifier,
                    NamePosition::TypeFunctionName,
                ),
            }),
            detail: None,
        });
    }
}
