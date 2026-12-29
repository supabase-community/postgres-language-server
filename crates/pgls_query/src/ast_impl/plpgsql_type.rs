use crate::protobuf::{PLpgSqlFunction, PLpgSqlType, PLpgSqlVar};

/// The OIDs of the types of the string category, `S` ([`pg_type.dat`]): `name`, `text`, `bpchar`
/// and `varchar`. libpg_query only knows the built-in types, so a type of an extension in this
/// category, like `citext`, has no OID in its tree.
///
/// [`pg_type.dat`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_type.dat#L50-L290
const STRING_TYPE_OIDS: [u32; 4] = [19, 25, 1042, 1043];

/// The OID of `text` ([`pg_type.dat`]).
///
/// [`pg_type.dat`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_type.dat#L81
const TEXT_OID: u32 = 25;

/// The OID of the type `refcursor`, of the variables that hold the name of a cursor.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_type.dat#L356
const REFCURSOR_OID: u32 = 1790;

impl PLpgSqlType {
    /// Whether the type is a built-in string type: `text`, `varchar`, `char(n)` or `name`, not an
    /// array of one.
    pub fn is_string(&self) -> bool {
        STRING_TYPE_OIDS.contains(&self.typoid)
    }

    /// Whether the type is `text`, which keeps any string as it is assigned. Not `char(n)`,
    /// which pads it, `name`, which truncates it, nor a domain, whose constraints may reject it.
    /// Nor `varchar`: libpg_query, without a catalog, keeps no length of `varchar(n)`, which
    /// rejects a longer string.
    pub fn is_text(&self) -> bool {
        self.typoid == TEXT_OID
    }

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

#[cfg(test)]
mod tests {
    use crate::protobuf::p_lpg_sql_datum::Node;

    #[test]
    fn string_types() {
        let result = crate::parse_plpgsql(
            "create function f(a text, b varchar(3), c character(2), d name, e pg_catalog.text, \
             f \"char\", g text[], h int, i public.text, j citext) returns void language plpgsql \
             as $$ begin end $$",
        )
        .unwrap();
        let strings: Vec<_> = result
            .function()
            .unwrap()
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(Node::Var(var)) => Some((var.refname.as_str(), var.datatype.as_ref()?)),
                _ => None,
            })
            .filter(|(_, datatype)| datatype.is_string())
            .map(|(name, _)| name)
            .collect();
        assert_eq!(strings, ["a", "b", "c", "d", "e"]);
    }
}
