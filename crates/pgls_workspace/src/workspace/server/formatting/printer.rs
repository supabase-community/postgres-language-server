//! Prints the statements of a document, except for those that are known to be formatted.

use std::sync::Arc;

use pgls_pretty_print::Terminator;
use pgls_query::NodeEnum;

use super::{
    statement::{self, PrintInput, Printed},
    style::FormatStyle,
};
use crate::workspace::{
    StatementId,
    server::document_cache::{DocumentCache, FormattedStatements},
};

/// Prints statements of one generation of a document in one style.
pub(super) struct StatementPrinter<'a> {
    cache: &'a DocumentCache,
    generation: u64,
    formatted: Arc<FormattedStatements>,
}

impl<'a> StatementPrinter<'a> {
    pub(super) fn new(cache: &'a DocumentCache, generation: u64, style: FormatStyle) -> Self {
        Self {
            cache,
            generation,
            formatted: cache.formatted(style),
        }
    }

    /// What the top-level statement `id`, whose tree is `ast`, is printed from.
    pub(super) fn input<'s>(&self, id: &'s StatementId, ast: &Arc<NodeEnum>) -> PrintInput<'s> {
        PrintInput::of(self.cache, id, ast, self.generation)
    }

    /// Prints `input`.
    pub(super) fn print(&self, input: PrintInput<'_>, terminator: Terminator) -> Printed {
        #[cfg(test)]
        PRINTED.with(|printed| printed.set(printed.get() + 1));
        statement::print(input, self.formatted.style(), terminator)
    }

    /// Prints the statement `id`, whose tree is `ast`, which a `;` ends and which has no
    /// placeholders of the host: nothing else than its text and the style decides what it prints
    /// as. `None` if it is known to be formatted, so that it stays as written and there is nothing
    /// to report. If it turns out to be, that is remembered.
    ///
    /// A build with debug assertions prints a statement that is known to be formatted anyway, and
    /// panics if it isn't.
    ///
    /// Cost: a lookup for a statement that is known to be formatted, else see
    /// [`statement::print`].
    pub(super) fn print_unless_formatted(
        &self,
        id: &StatementId,
        ast: &Arc<NodeEnum>,
    ) -> Option<Printed> {
        if self.formatted.contains(id) {
            #[cfg(debug_assertions)]
            {
                let style = self.formatted.style();
                let printed = statement::print(self.input(id, ast), style, Terminator::Semicolon);
                assert!(
                    printed.is_unchanged(id.content()),
                    "a statement known to be formatted isn't: {:?}",
                    id.content()
                );
            }
            return None;
        }
        let printed = self.print(self.input(id, ast), Terminator::Semicolon);
        if printed.is_unchanged(id.content()) {
            self.cache
                .add_formatted(&self.formatted, id, self.generation);
        }
        Some(printed)
    }
}

#[cfg(test)]
thread_local! {
    static PRINTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many statements were printed on this thread, without those that a debug build only checks.
#[cfg(test)]
pub(super) fn printed_on_this_thread() -> usize {
    PRINTED.get()
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use pgls_pretty_print::FormatConfig;

    use super::*;

    /// The check that debug builds make: tests, the simulation and the fuzzers.
    #[test]
    #[should_panic(expected = "a statement known to be formatted isn't")]
    fn a_statement_wrongly_known_to_be_formatted_is_found() {
        let cache = DocumentCache::new(0);
        let style = FormatStyle {
            config: FormatConfig::default(),
            skip_fn_bodies: false,
        };
        let id = StatementId::new("SELECT  1;");
        let parsed = cache.parse(&id, 0);
        let ast = parsed.as_ref().as_ref().unwrap();
        let printer = StatementPrinter::new(&cache, 0, style);
        cache.add_formatted(&printer.formatted, &id, 0);
        printer.print_unless_formatted(&id, ast);
    }
}
