use crate::protobuf::{Node, TypeName};
use crate::{NameParts, NodeEnum, QualifiedName};

impl TypeName {
    /// The type that `text` names, read like the type of a cast, as PL/pgSQL's
    /// [`parse_datatype`] reads the type of a declaration. `None` if it isn't one, like
    /// `users%rowtype`.
    ///
    /// Cost: a parse of `select null::{text}`.
    ///
    /// [`parse_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3844
    pub fn parse(text: &str) -> Option<TypeName> {
        let NodeEnum::SelectStmt(select) = crate::parse(&format!("select null::{text}"))
            .ok()?
            .into_root()?
        else {
            return None;
        };
        let [target] = select.target_list.as_slice() else {
            return None;
        };
        let Some(NodeEnum::ResTarget(target)) = target.node.as_ref() else {
            return None;
        };
        match target.val.as_deref()?.node.as_ref()? {
            NodeEnum::TypeCast(cast) => cast.type_name.clone(),
            _ => None,
        }
    }

    /// Whether this is `record` or `pg_catalog.record`, not an array of it.
    pub fn is_record(&self) -> bool {
        !self.pct_type
            && self.array_bounds.is_empty()
            && NameParts::of(&self.names).is_some_and(|parts| {
                matches!(parts.as_slice(), ["record"] | ["pg_catalog", "record"])
            })
    }

    /// Whether this is the type `pg_catalog.{name}`, written with its schema or as a keyword
    /// that names it there, like `boolean` and `integer` ([`SystemTypeName`]), not an array of
    /// it and without a type modifier. Not a name like `bool` without its schema, which Postgres
    /// looks up in the search path.
    ///
    /// [`SystemTypeName`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19133
    pub fn is_catalog_type(&self, name: &str) -> bool {
        !self.pct_type
            && self.array_bounds.is_empty()
            && self.typmods.is_empty()
            && NameParts::of(&self.names)
                .is_some_and(|parts| parts.as_slice() == ["pg_catalog", name])
    }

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

    /// The type that `text` names as written ([`Self::to_name_string`]), if libpg_query can't
    /// compile it ([`Self::needs_catalog`]). Text without a `.`, `"`, `[` or `array` names an
    /// unqualified type that isn't an array, which libpg_query compiles, so it isn't parsed.
    ///
    /// Cost: a parse of `text` as a type ([`Self::parse`]), unless it is such a text.
    pub fn needs_catalog_as_written(text: &str) -> Option<String> {
        let may_need_catalog =
            text.contains(['.', '"', '[']) || text.to_ascii_lowercase().contains("array");
        if !may_need_catalog {
            return None;
        }
        Self::parse(text)
            .filter(Self::needs_catalog)?
            .to_name_string()
    }

    /// Replaces the type with the type `name` of `pg_catalog`, like `text`, if libpg_query can't
    /// compile it ([`Self::needs_catalog`]) and returns it as written, like
    /// [`TypeNameToString`]. `SETOF` stays.
    ///
    /// [`TypeNameToString`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_type.c#L439
    pub(crate) fn replace_with(&mut self, name: &str) -> Option<String> {
        if !self.needs_catalog() {
            return None;
        }
        let written = self.to_name_string()?;
        *self = TypeName {
            names: vec![Node {
                node: Some(NodeEnum::String(crate::protobuf::String {
                    sval: name.to_owned(),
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
    use crate::protobuf::TypeName;

    fn type_name(type_name: &str) -> TypeName {
        TypeName::parse(type_name).unwrap()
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
            assert_eq!(
                TypeName::needs_catalog_as_written(written).is_some(),
                needs_catalog,
                "{written}"
            );
        }
    }

    #[test]
    fn knows_records() {
        for (written, is_record) in [
            ("record", true),
            ("pg_catalog.record", true),
            ("\"record\"", true),
            ("record[]", false),
            ("public.record", false),
            ("mood", false),
        ] {
            assert_eq!(type_name(written).is_record(), is_record, "{written}");
        }
        assert_eq!(TypeName::parse("users%rowtype"), None);
    }
}
