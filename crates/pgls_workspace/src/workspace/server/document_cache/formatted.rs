//! Which statements of a document are known to be formatted. The `StatementPrinter` of the formatter
//! reads and fills it.

use std::sync::Arc;

use parking_lot::Mutex;
use rustc_hash::FxHashSet;

use crate::workspace::{StatementId, server::formatting::FormatStyle};

/// The statements that are known to be formatted in one style. They are kept until the statement is
/// no longer in the document, like its parse result.
///
/// A set takes about 50 bytes per statement, which isn't counted in [`DocumentCache::usage`]: the
/// parse result of the statement is, and takes much more.
///
/// [`DocumentCache::usage`]: super::DocumentCache::usage
pub(crate) struct FormattedStatements {
    style: FormatStyle,
    statements: Mutex<FxHashSet<StatementId>>,
}

impl FormattedStatements {
    pub(crate) fn style(&self) -> &FormatStyle {
        &self.style
    }

    /// Cost: a lookup.
    pub(crate) fn contains(&self, statement: &StatementId) -> bool {
        self.statements.lock().contains(statement)
    }

    /// Adds `statement` if `may_insert` returns `true`, see
    /// [`PgQueryStore::get_or_cache_ast`](super::parse::PgQueryStore::get_or_cache_ast).
    pub(super) fn insert(&self, statement: &StatementId, may_insert: impl Fn() -> bool) {
        let mut statements = self.statements.lock();
        if may_insert() {
            statements.insert(statement.clone());
        }
    }
}

/// The [`FormattedStatements`] of the style that a document was last formatted in.
#[derive(Default)]
pub(super) struct FormattedStore {
    current: Mutex<Option<Arc<FormattedStatements>>>,
}

impl FormattedStore {
    /// The statements that are known to be formatted in `style`. Another style than the last one
    /// starts with none. A request that still formats in the last style keeps its set for itself.
    pub(super) fn in_style(&self, style: FormatStyle) -> Arc<FormattedStatements> {
        let mut current = self.current.lock();
        if let Some(current) = &*current
            && current.style == style
        {
            return Arc::clone(current);
        }
        let formatted = Arc::new(FormattedStatements {
            style,
            statements: Mutex::default(),
        });
        *current = Some(Arc::clone(&formatted));
        formatted
    }

    /// Forgets every statement.
    pub(super) fn clear(&self) {
        self.current.lock().take();
    }

    pub(super) fn remove(&self, statement: &StatementId) {
        if let Some(current) = &*self.current.lock() {
            current.statements.lock().remove(statement);
        }
    }

    /// Shrinks the set if it is less than a quarter full, like [`super::parse::shrink`].
    pub(super) fn shrink(&self) {
        if let Some(current) = &*self.current.lock() {
            let mut statements = current.statements.lock();
            if statements.capacity() > 4 * statements.len().max(16) {
                statements.shrink_to_fit();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pgls_pretty_print::FormatConfig;

    use super::*;

    fn style(skip_fn_bodies: bool) -> FormatStyle {
        FormatStyle {
            config: FormatConfig::default(),
            skip_fn_bodies,
        }
    }

    #[test]
    fn a_style_only_has_the_statements_formatted_in_it() {
        let store = FormattedStore::default();
        let id = StatementId::new("select 1;");
        let first = store.in_style(style(false));
        first.insert(&id, || true);
        assert!(store.in_style(style(false)).contains(&id));

        let second = store.in_style(style(true));
        assert!(!second.contains(&id));
        // A request that still formats in the first style.
        first.insert(&StatementId::new("select 2;"), || true);
        assert!(!second.contains(&StatementId::new("select 2;")));
        // Also after a change back.
        assert!(!store.in_style(style(false)).contains(&id));
    }

    #[test]
    fn a_statement_that_left_the_document_is_forgotten() {
        let store = FormattedStore::default();
        let formatted = store.in_style(style(false));
        let id = StatementId::new("select 1;");
        formatted.insert(&id, || true);
        store.remove(&id);
        assert!(!formatted.contains(&id));
        // By a request on the content from before that.
        formatted.insert(&id, || false);
        assert!(!formatted.contains(&id));

        formatted.insert(&id, || true);
        store.clear();
        assert!(!store.in_style(style(false)).contains(&id));
    }
}
