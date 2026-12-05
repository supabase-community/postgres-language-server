use crate::protobuf::{Node, TypeName};
use crate::{NodeEnum, QualifiedName};

impl TypeName {
    /// The names of the types that libpg_query knows without a catalog, those of `pg_catalog`,
    /// sorted. `build.rs` reads them from [`pg_query_pg_type.c`].
    ///
    /// [`pg_query_pg_type.c`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/include/pg_query_pg_type.c
    const BUILTIN_NAMES: &[&str] = include!(concat!(env!("OUT_DIR"), "/builtin_types.rs"));

    /// Whether libpg_query, which has no catalog, fails on a PL/pgSQL parameter, result or
    /// variable of this type that Postgres may accept:
    ///
    /// - `%TYPE` in a signature is [not implemented],
    /// - a type in a schema other than `pg_catalog` or `public` is [not implemented either],
    /// - a type it doesn't know in `public`, or unqualified, it [reads as `record`], so an array
    ///   of one as `_record`, which PL/pgSQL rejects.
    ///
    /// A `record` that stands for a type it doesn't know is a variable of unknown type, which
    /// PL/pgSQL compiles. A type of `pg_catalog` it doesn't know, and a three-part name, fail in
    /// Postgres as well, or nearly always.
    ///
    /// [not implemented]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_backend_parser_parse_type.c#L104-L106
    /// [not implemented either]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_backend_catalog_namespace.c#L962
    /// [reads as `record`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_backend_utils_cache_syscache.c#L332-L344
    pub(crate) fn needs_catalog(&self) -> bool {
        if self.pct_type {
            return true;
        }
        let Some(name) = QualifiedName::of_type_name(self) else {
            return false;
        };
        let is_array = !self.array_bounds.is_empty();
        match (name.catalog, name.schema) {
            (Some(_), _) | (None, Some("pg_catalog")) => false,
            (None, Some("public")) => is_array,
            (None, Some(_)) => true,
            (None, None) => is_array && Self::BUILTIN_NAMES.binary_search(&name.name).is_err(),
        }
    }

    /// Replaces the type with `text` if libpg_query can't compile it ([`Self::needs_catalog`])
    /// and returns it as written, like [`TypeNameToString`]. `SETOF` stays.
    ///
    /// [`TypeNameToString`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_type.c#L439
    pub(crate) fn replace_with_text(&mut self) -> Option<String> {
        if !self.needs_catalog() {
            return None;
        }
        let written = self.to_name_string()?;
        *self = TypeName {
            names: vec![Node {
                node: Some(NodeEnum::String(crate::protobuf::String {
                    sval: "text".to_owned(),
                })),
            }],
            setof: self.setof,
            typemod: -1,
            location: self.location,
            ..TypeName::default()
        };
        Some(written)
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeEnum;
    use crate::protobuf::TypeName;

    /// The type of the cast `null::{type_name}`.
    fn type_name(type_name: &str) -> TypeName {
        let sql = format!("select null::{type_name}");
        let NodeEnum::SelectStmt(select) = crate::parse(&sql).unwrap().into_root().unwrap() else {
            panic!("{sql}");
        };
        let Some(NodeEnum::ResTarget(target)) = select.target_list[0].node.as_ref() else {
            panic!("{select:?}");
        };
        let Some(NodeEnum::TypeCast(cast)) = target.val.as_ref().unwrap().node.as_ref() else {
            panic!("{target:?}");
        };
        cast.type_name.clone().unwrap()
    }

    #[test]
    fn knows_which_types_need_a_catalog() {
        assert!(TypeName::BUILTIN_NAMES.is_sorted());
        assert!(TypeName::BUILTIN_NAMES.contains(&"int4"));
        for (written, needs_catalog) in [
            ("int", false),
            ("int[]", false),
            ("text array", false),
            ("character varying(10)[]", false),
            ("_int4", false),
            ("record", false),
            // A record of unknown type.
            ("my_type", false),
            ("public.my_type", false),
            ("pg_catalog.int4[]", false),
            ("my_type[]", true),
            ("\"My Type\"[3]", true),
            ("my_type array", true),
            ("public.my_type[]", true),
            ("public.int4[]", true),
            ("auth.users", true),
            ("auth.users[]", true),
            ("db.auth.users", false),
        ] {
            assert_eq!(
                type_name(written).needs_catalog(),
                needs_catalog,
                "{written}"
            );
        }
    }
}
