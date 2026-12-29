use crate::{
    NodeEnum,
    protobuf::{VariableSetKind, VariableSetStmt, a_const},
};

impl VariableSetStmt {
    /// The values of `SET name = a, b`, each with its location. Each is one item of the list as
    /// written, like [`flatten_set_variable_args`] keeps it for a list setting like
    /// `search_path`: an unquoted name downcased, a quoted name or a string as it is. `None` for
    /// `FROM CURRENT`, `TO DEFAULT` and `RESET`, and when a value isn't a string, like a number.
    ///
    /// [`flatten_set_variable_args`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/misc/guc_funcs.c#L192
    pub fn string_values(&self) -> Option<Vec<(&str, i32)>> {
        if self.kind() != VariableSetKind::VarSetValue || self.args.is_empty() {
            return None;
        }
        self.args
            .iter()
            .map(|arg| match arg.node.as_ref()? {
                NodeEnum::AConst(value) => match value.val.as_ref()? {
                    a_const::Val::Sval(string) => Some((string.sval.as_str(), value.location)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }
}
