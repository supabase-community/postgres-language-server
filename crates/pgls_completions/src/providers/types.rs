use pgls_catalog::{PostgresType, Snapshot, TypeKind};
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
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
pub(crate) fn complete_types<'a>(schema: &'a Snapshot, builder: &mut CompletionBuilder<'a>) {
    let types = schema.types.iter().filter(|ty| {
        !ty.is_array && (ty.typtype.get() != Some(TypeKind::Pseudo) || ty.name == "record")
    });
    for ty in types {
        let relevance = CompletionRelevanceData::Type(ty);

        builder.add_item(PossibleCompletionItem {
            label: ty.name.as_str().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(ty.schema.as_str()),
            kind: CompletionItemKind::Type,
            completion_text: ItemText::Type(ty),
            detail: None,
        });
    }
}

pub(super) fn get_completion_text(ctx: &TreesitterContext, ty: &PostgresType) -> CompletionText {
    let qualifier = (ty.schema != "pg_catalog").then_some(Qualifier::Schema(&ty.schema));
    CompletionText {
        is_snippet: false,
        range: get_range_to_replace(ctx),
        text: with_schema_or_alias(ctx, &ty.name, qualifier, NamePosition::TypeFunctionName),
    }
}
