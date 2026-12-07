use crate::protobuf::{PLpgSqlFunction, PLpgSqlType, PLpgSqlVar};

/// The OID of the type `refcursor`, of the variables that hold the name of a cursor.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_type.dat#L356
const REFCURSOR_OID: u32 = 1790;

impl PLpgSqlType {
    /// Whether the type is `refcursor`, the type of cursor variables, bound ones included.
    pub fn is_refcursor(&self) -> bool {
        self.typoid == REFCURSOR_OID
    }
}

impl PLpgSqlFunction {
    /// Whether the function returns `refcursor`, the name of a cursor.
    pub fn returns_refcursor(&self) -> bool {
        self.fn_rettype == REFCURSOR_OID
    }
}

impl PLpgSqlVar {
    /// Whether the variable is a `refcursor`, like a cursor variable.
    pub fn is_refcursor(&self) -> bool {
        self.datatype
            .as_ref()
            .is_some_and(PLpgSqlType::is_refcursor)
    }
}
