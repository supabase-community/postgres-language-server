use pgls_query::protobuf::AlterFunctionStmt;

use crate::Behavior;
use crate::catalog::Catalog;
use crate::lookup::{Lookup, Origin};

/// `ALTER FUNCTION`. Models the volatility change of [`AlterFunction`]; the other options don't
/// change what the catalog knows about a function.
///
/// [`AlterFunction`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L1361
pub(super) fn apply_alter_function_stmt(
    c: &mut Catalog,
    n: &AlterFunctionStmt,
    search_path: &[String],
) {
    let Some(volatility) = Behavior::of_options(&n.actions) else {
        return;
    };
    let Some(object) = &n.func else {
        return;
    };
    // If the overload can't be identified, its function set becomes unknown.
    if let Lookup::Found(function) = c.take_function(object, search_path) {
        let mut function = std::sync::Arc::unwrap_or_clone(function);
        function.volatility = Some(volatility);
        function.origin = Origin::File;
        c.add_function(function);
    }
}
