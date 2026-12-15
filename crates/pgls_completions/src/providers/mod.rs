mod columns;
mod functions;
pub(crate) mod helper;
mod keywords;
mod named_arguments;
mod parameters;
mod policies;
mod roles;
mod schemas;
mod tables;
mod types;

pub(crate) use columns::*;
pub(crate) use functions::*;
pub(crate) use keywords::*;
pub(crate) use named_arguments::*;
pub(crate) use parameters::*;
pub(crate) use policies::*;
pub(crate) use roles::*;
pub(crate) use schemas::*;
pub(crate) use tables::*;
pub(crate) use types::*;

use pgls_catalog::{Column, Function, PostgresType, Table};
use pgls_treesitter::TreesitterContext;

use crate::CompletionText;

/// The text a candidate inserts, built only if it is among the items returned: quoting and
/// qualifying a name, and the snippet of a function's arguments, cost more than scoring it.
#[derive(Debug)]
pub(crate) enum ItemText<'a> {
    /// Built by the provider, for the candidates of which there are few.
    Ready(CompletionText),
    Function(&'a Function),
    Column(&'a Column),
    Table(&'a Table),
    Type(&'a PostgresType),
    /// The label, replacing the word at the cursor.
    Keyword,
}

impl ItemText<'_> {
    pub(crate) fn build(&self, ctx: &TreesitterContext, label: &str) -> CompletionText {
        match self {
            Self::Ready(text) => text.clone(),
            Self::Function(function) => functions::get_completion_text(ctx, function),
            Self::Column(column) => columns::get_completion_text(ctx, column),
            Self::Table(table) => tables::get_completion_text(ctx, table),
            Self::Type(ty) => types::get_completion_text(ctx, ty),
            Self::Keyword => CompletionText {
                text: label.to_owned(),
                range: helper::get_keyword_range_to_replace(ctx),
                is_snippet: false,
            },
        }
    }
}
