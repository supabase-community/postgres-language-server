use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{HashMap, hash_map::Entry},
};

use crate::{
    CompletionItemKind,
    item::CompletionItem,
    providers::ItemText,
    relevance::{
        filtering::CompletionFilter,
        keyword_parser::KeywordParser,
        scoring::{CompletionScore, TypedInput},
    },
};

use crate::relevance::scoring;
use pgls_treesitter::TreesitterContext;

/// A candidate. Its strings borrow from the catalog where they can, and its text is built only
/// if it is among the items returned, see [`CompletionBuilder::finish`]: most of the thousands
/// of candidates of a catalog are scored and then left out.
#[derive(Debug)]
pub(crate) struct PossibleCompletionItem<'a> {
    pub label: Cow<'a, str>,
    pub description: Description<'a>,
    pub kind: CompletionItemKind,
    pub score: CompletionScore<'a>,
    pub filter: CompletionFilter<'a>,
    pub completion_text: ItemText<'a>,
    pub detail: Option<Cow<'a, str>>,
}

impl PossibleCompletionItem<'_> {
    /// The order of the items: the best first.
    fn compare(&self, other: &Self) -> Ordering {
        other
            .score
            .get_score()
            .cmp(&self.score.get_score())
            .then_with(|| self.label.cmp(&other.label))
            .then_with(|| self.description.compare(&other.description))
    }
}

/// The description of a candidate, in parts that are joined only for the items returned. It is
/// compared like the joined text.
#[derive(Debug)]
pub(crate) struct Description<'a>([Cow<'a, str>; 3]);

impl<'a> Description<'a> {
    pub(crate) fn new(text: impl Into<Cow<'a, str>>) -> Self {
        Self([text.into(), Cow::Borrowed(""), Cow::Borrowed("")])
    }

    /// The description `first` `second` `third`, joined without separators.
    pub(crate) fn joined(first: &'a str, second: &'a str, third: &'a str) -> Self {
        Self([first.into(), second.into(), third.into()])
    }

    fn bytes(&self) -> impl Iterator<Item = u8> + '_ {
        self.0.iter().flat_map(|part| part.bytes())
    }

    fn is_single(&self) -> bool {
        self.0[1].is_empty() && self.0[2].is_empty()
    }

    /// Compares like `str`: bytewise, and a prefix first.
    fn compare(&self, other: &Self) -> Ordering {
        if self.is_single() && other.is_single() {
            self.0[0].cmp(&other.0[0])
        } else {
            self.bytes().cmp(other.bytes())
        }
    }

    fn equals(&self, other: &Self) -> bool {
        self.compare(other) == Ordering::Equal
    }

    fn text(&self) -> String {
        self.0.concat()
    }
}

pub(crate) struct CompletionBuilder<'a> {
    /// The items that passed their filter.
    items: Vec<PossibleCompletionItem<'a>>,
    ctx: &'a TreesitterContext<'a>,
    /// Parses the statement for the filters of keywords, see [`CompletionFilter::is_relevant`].
    keyword_parser: KeywordParser<'a>,
}

impl<'a> CompletionBuilder<'a> {
    pub(crate) fn new(ctx: &'a TreesitterContext<'a>) -> Self {
        CompletionBuilder {
            items: vec![],
            ctx,
            keyword_parser: KeywordParser::new(ctx),
        }
    }

    /// Adds `item` if its filter lets it through.
    pub(crate) fn add_item(&mut self, item: PossibleCompletionItem<'a>) {
        if self.is_relevant(&item.filter) {
            self.items.push(item);
        }
    }

    /// Whether an item with `filter` is relevant at the cursor. A provider asks before it builds
    /// an item whose text is costly, of which most are filtered out, e.g. the thousands of
    /// functions and columns of a catalog, and then adds it with [`Self::add_relevant_item`].
    pub(crate) fn is_relevant(&mut self, filter: &CompletionFilter<'a>) -> bool {
        filter
            .is_relevant(self.ctx, &mut self.keyword_parser)
            .is_some()
    }

    /// Adds `item`, whose filter [`Self::is_relevant`] let through.
    pub(crate) fn add_relevant_item(&mut self, item: PossibleCompletionItem<'a>) {
        self.items.push(item);
    }

    /// Scores the items and returns the best [`crate::LIMIT`], building the text of only these.
    ///
    /// Cost: O(n log n) comparisons of the n items that pass their filter and score, which are
    /// sorted by reference rather than moved.
    pub(crate) fn finish(self, shared: &scoring::SharedTableNames) -> Vec<CompletionItem> {
        let mut items = self.items;

        let input = TypedInput::new(self.ctx);
        for item in items.iter_mut() {
            item.score.calc_score(self.ctx, &input, shared);
        }
        rank_repeated_columns_low(&mut items, shared);

        let mut ranked: Vec<&PossibleCompletionItem> = items
            .iter()
            .filter(|item| !item.score.should_skip())
            .collect();

        ranked.sort_by(|a, b| a.compare(b));

        // Only the same object offered twice is a duplicate, e.g. the overloads of a function.
        // Same-named columns of different tables differ in their description.
        ranked.dedup_by(|a, b| {
            a.kind == b.kind && a.label == b.label && a.description.equals(&b.description)
        });
        ranked.truncate(crate::LIMIT);

        let should_preselect_first_item = should_preselect_first_item(&ranked);

        /*
         * LSP Clients themselves sort the completion items.
         * They'll use the `sort_text` property if present (or fallback to the `label`).
         * Since our items are already sorted, we're 'hijacking' the sort_text.
         * We're simply adding the index of the item, padded by zeroes to the max length.
         */
        let max_padding = ranked.len().to_string().len();

        let ctx = self.ctx;
        ranked
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let preselected = idx == 0 && should_preselect_first_item;
                let label = item.label.to_string();

                CompletionItem {
                    description: item.description.text(),
                    kind: item.kind,
                    completion_text: Some(item.completion_text.build(ctx, &label)),
                    label,
                    preselected,
                    detail: item.detail.as_deref().map(str::to_owned),

                    // wonderous Rust syntax ftw
                    sort_text: format!("{idx:0>max_padding$}"),
                }
            })
            .collect()
    }
}

/// Ranks a column low if another schema has the same column in its table of the same name, and
/// the search path finds neither table: the best of them stands for all, so that every column
/// name is offered before one repeats.
///
/// Cost: O(items), and nothing unless the statement names such a table.
fn rank_repeated_columns_low(
    items: &mut [PossibleCompletionItem],
    shared: &scoring::SharedTableNames,
) {
    if !shared.has_unresolved() {
        return;
    }
    let mut best: HashMap<(&str, &str), usize> = HashMap::new();
    let mut repeated = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(table) = item.score.unresolved_table(shared) else {
            continue;
        };
        if item.score.should_skip() {
            continue;
        }
        match best.entry((table, item.label.as_ref())) {
            Entry::Vacant(entry) => {
                entry.insert(index);
            }
            Entry::Occupied(mut entry) => {
                let other = items.get(*entry.get());
                if other.is_some_and(|other| item.compare(other) == Ordering::Less) {
                    repeated.push(entry.insert(index));
                } else {
                    repeated.push(index);
                }
            }
        }
    }
    for index in repeated {
        if let Some(item) = items.get_mut(index) {
            item.score.rank_as_not_mentioned();
        }
    }
}

fn should_preselect_first_item(items: &[&PossibleCompletionItem]) -> bool {
    let mut items_iter = items.iter();
    let first = items_iter.next();
    let second = items_iter.next();

    first.is_some_and(|f| match second {
        Some(s) => (f.score.get_score() - s.score.get_score()) > 15,
        None => true,
    }) && items.len() >= 10
}

#[cfg(test)]
mod tests {
    use super::Description;

    /// A description is sorted and deduplicated like its joined text.
    #[test]
    fn compares_descriptions_like_their_text() {
        let descriptions = [
            Description::new(""),
            Description::new("public"),
            Description::new("public.t"),
            Description::new("Schema: public"),
            Description::joined("Schema: ", "public", ""),
            Description::joined("Schema: ", "pg_catalog", ""),
            Description::joined("public", ".", "t"),
            Description::joined("public", ".", "t2"),
            Description::joined("public", ".", ""),
            Description::joined("pub", "lic.", "t"),
            Description::joined("é", ".", "a"),
            Description::joined("z", "", ""),
        ];
        for a in &descriptions {
            for b in &descriptions {
                assert_eq!(a.compare(b), a.text().cmp(&b.text()), "{a:?} {b:?}");
                assert_eq!(a.equals(b), a.text() == b.text(), "{a:?} {b:?}");
            }
        }
    }
}
