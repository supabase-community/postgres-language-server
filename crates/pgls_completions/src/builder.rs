use crate::{
    CompletionItemKind, CompletionText,
    item::CompletionItem,
    relevance::{
        filtering::CompletionFilter,
        scoring::{CompletionScore, TypedInput},
    },
};

use pgls_treesitter::TreesitterContext;

#[derive(Debug)]
pub(crate) struct PossibleCompletionItem<'a> {
    pub label: String,
    pub description: String,
    pub kind: CompletionItemKind,
    pub score: CompletionScore<'a>,
    pub filter: CompletionFilter<'a>,
    pub completion_text: Option<CompletionText>,
    pub detail: Option<String>,
}

pub(crate) struct CompletionBuilder<'a> {
    /// The items that passed their filter.
    items: Vec<PossibleCompletionItem<'a>>,
    ctx: &'a TreesitterContext<'a>,
    /// The tree the filters of keywords parse with, see [`CompletionFilter::is_relevant`].
    shared_tree: tree_sitter::Tree,
}

impl<'a> CompletionBuilder<'a> {
    pub(crate) fn new(ctx: &'a TreesitterContext) -> Self {
        CompletionBuilder {
            items: vec![],
            ctx,
            shared_tree: ctx.tree.clone(),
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
            .is_relevant(self.ctx, &mut self.shared_tree)
            .is_some()
    }

    /// Adds `item`, whose filter [`Self::is_relevant`] let through.
    pub(crate) fn add_relevant_item(&mut self, item: PossibleCompletionItem<'a>) {
        self.items.push(item);
    }

    pub(crate) fn finish(self) -> Vec<CompletionItem> {
        let mut items = self.items;

        let input = TypedInput::new(self.ctx);
        for item in items.iter_mut() {
            item.score.calc_score(self.ctx, &input);
        }

        items.retain(|i| !i.score.should_skip());

        items.sort_by(|a, b| {
            b.score
                .get_score()
                .cmp(&a.score.get_score())
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.description.cmp(&b.description))
        });

        // Only the same object offered twice is a duplicate, e.g. the overloads of a function.
        // Same-named columns of different tables differ in their description.
        items.dedup_by(|a, b| {
            a.kind == b.kind && a.label == b.label && a.description == b.description
        });
        items.truncate(crate::LIMIT);

        let should_preselect_first_item = should_preselect_first_item(&items);

        /*
         * LSP Clients themselves sort the completion items.
         * They'll use the `sort_text` property if present (or fallback to the `label`).
         * Since our items are already sorted, we're 'hijacking' the sort_text.
         * We're simply adding the index of the item, padded by zeroes to the max length.
         */
        let max_padding = items.len().to_string().len();

        items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let preselected = idx == 0 && should_preselect_first_item;

                CompletionItem {
                    description: item.description,
                    kind: item.kind,
                    label: item.label,
                    preselected,
                    detail: item.detail,

                    // wonderous Rust syntax ftw
                    sort_text: format!("{idx:0>max_padding$}"),
                    completion_text: item.completion_text,
                }
            })
            .collect()
    }
}

fn should_preselect_first_item(items: &Vec<PossibleCompletionItem>) -> bool {
    let mut items_iter = items.iter();
    let first = items_iter.next();
    let second = items_iter.next();

    first.is_some_and(|f| match second {
        Some(s) => (f.score.get_score() - s.score.get_score()) > 15,
        None => true,
    }) && items.len() >= 10
}
