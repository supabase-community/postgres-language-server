//! Facts about a single type: its base type, category, and array element, and the
//! conversion between type names and type identities.

use std::borrow::Cow;
use std::sync::Arc;

use crate::Catalog;
use crate::typing::{Decision, Type, TypeId, TypedColumn};
use crate::{Lookup, TypeInfo, TypeKind};
use pgls_query::QualifiedName;
use pgls_query::protobuf;
use pgls_tokenizer::NamePosition;

/// The type with this identity. Unknown if it is missing too, as an identity always comes from
/// the catalog.
pub(super) fn info(c: &Catalog, id: &TypeId) -> Decision<Arc<TypeInfo>> {
    match c.type_by_id(id) {
        Lookup::Found(t) => Decision::Known(t),
        _ => Decision::Unknown,
    }
}

/// The identity of the builtin type `pg_catalog.<name>`, `None` if it certainly does not exist.
/// Unlike [`Catalog::builtin_type`], this tells a missing type from an unknown one.
pub(super) fn lookup_builtin(c: &Catalog, name: &str) -> Decision<Option<TypeId>> {
    c.type_(Some("pg_catalog"), name, &[])
        .into_decision()
        .map(|t| t.and_then(|t| t.id.clone()))
}

/// The most domains [`base_type`] follows. Postgres' catalog has no cycles, but a snapshot
/// from JSON may.
const BASE_TYPE_DOMAINS_MAX: usize = 64;

/// Port of [`getBaseType`]: the type a domain is based on, through nested domains.
///
/// [`getBaseType`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L2823
pub fn base_type(c: &Catalog, id: &TypeId) -> Decision<TypeId> {
    let mut current = id.clone();
    for _ in 0..BASE_TYPE_DOMAINS_MAX {
        let meta = match info(c, &current) {
            Decision::Known(t) => t,
            Decision::Unknown => return Decision::Unknown,
        };
        match meta.kind {
            Some(TypeKind::Domain) => {}
            Some(_) => return Decision::Known(current),
            None => return Decision::Unknown,
        }
        let Some(base) = meta.base.clone() else {
            return Decision::Unknown;
        };
        if base == current {
            return Decision::Known(current);
        }
        current = base;
    }
    tracing::warn!(
        "The base type of {id:?} is more than {BASE_TYPE_DOMAINS_MAX} domains away; the catalog \
         may have a cycle of domains"
    );
    Decision::Unknown
}

/// The `typcategory` and `typispreferred` of a type. Port of [`get_type_category_preferred`],
/// which [`TypeCategory`] and [`IsPreferredType`] read.
///
/// [`get_type_category_preferred`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L3012
/// [`TypeCategory`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L2979
/// [`IsPreferredType`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L2998
pub(crate) fn type_category(c: &Catalog, id: &TypeId) -> Decision<(char, bool)> {
    match info(c, id) {
        Decision::Known(t) => match (t.category, t.preferred) {
            (Some(category), Some(preferred)) => Decision::Known((category, preferred)),
            _ => Decision::Unknown,
        },
        Decision::Unknown => Decision::Unknown,
    }
}

/// Port of [`lookup_rowtype_tupdesc_domain`] that doesn't fail: the type whose attributes the
/// values of `info` have, the base type of a domain, through nested domains, or else the type
/// itself, like PL/pgSQL's record variables and SQL functions' composite parameters see them.
/// Its [`TypeInfo::attributes`] are known for a composite type. `None` if a domain's base type
/// isn't known.
///
/// Cost: a lookup per domain, see [`base_type`].
///
/// [`lookup_rowtype_tupdesc_domain`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/typcache.c#L1971
pub fn lookup_rowtype_domain(c: &Catalog, info: Arc<TypeInfo>) -> Option<Arc<TypeInfo>> {
    if info.kind != Some(TypeKind::Domain) {
        return Some(info);
    }
    match base_type(c, info.id.as_ref()?) {
        Decision::Known(base) => c.type_by_id(&base).found(),
        Decision::Unknown => None,
    }
}

/// Port of [`type_is_rowtype`]: whether the values of the type are rows: `record`, a composite
/// type, or a domain over one. Unknown for unknown literals and other pseudo-types.
///
/// [`type_is_rowtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L2957
pub fn type_is_rowtype(c: &Catalog, ty: &Type) -> Decision<bool> {
    let id = match ty {
        Type::Record(_) => return Decision::Known(true),
        Type::UnknownLiteral => return Decision::Unknown,
        Type::Named(id) => id,
    };
    match lookup_builtin(c, "record") {
        Decision::Known(Some(record)) if record == *id => return Decision::Known(true),
        Decision::Known(_) => {}
        Decision::Unknown => return Decision::Unknown,
    }
    match base_type(c, id).map(|base| info(c, &base)) {
        Decision::Known(Decision::Known(t)) => match t.kind {
            Some(TypeKind::Composite) => Decision::Known(true),
            Some(TypeKind::Pseudo) | None => Decision::Unknown,
            Some(_) => Decision::Known(false),
        },
        _ => Decision::Unknown,
    }
}

/// Port of [`type_is_array`]: whether the type has an element type.
///
/// [`type_is_array`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/utils/lsyscache.h#L218
pub(crate) fn is_array(c: &Catalog, id: &TypeId) -> Decision<bool> {
    match info(c, id) {
        Decision::Known(t) => Decision::Known(t.element.is_some()),
        Decision::Unknown => Decision::Unknown,
    }
}

/// Port of [`type_is_array_domain`]: whether the type is an array or a domain over one.
///
/// [`type_is_array_domain`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/utils/lsyscache.h#L220
pub(crate) fn is_array_domain(c: &Catalog, id: &TypeId) -> Decision<bool> {
    match base_type(c, id) {
        Decision::Known(base) => is_array(c, &base),
        Decision::Unknown => Decision::Unknown,
    }
}

/// Port of [`get_element_type`]: the element type of a true array type.
///
/// [`get_element_type`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L3061
pub(crate) fn array_element(c: &Catalog, id: &TypeId) -> Decision<Option<TypeId>> {
    match info(c, id) {
        Decision::Known(t) => Decision::Known(t.element.clone()),
        Decision::Unknown => Decision::Unknown,
    }
}

/// A serial pseudo-type. In a column of `CREATE TABLE` or `ALTER TABLE ... ADD COLUMN`,
/// Postgres turns it into an integer column with a sequence as its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerialType {
    /// `smallserial` or `serial2`.
    SmallSerial,
    /// `serial` or `serial4`.
    Serial,
    /// `bigserial` or `serial8`.
    BigSerial,
}

impl SerialType {
    /// The integer type that the column gets, e.g. `int4` for `serial`.
    pub fn integer_type(self) -> &'static str {
        match self {
            Self::SmallSerial => "int2",
            Self::Serial => "int4",
            Self::BigSerial => "int8",
        }
    }
}

/// The serial pseudo-type that a column type names, if any. Port of the check in
/// [`transformColumnDefinition`]: only a single unqualified name without `%TYPE` is a serial
/// type, so `pg_catalog.serial` is not (and doesn't exist), and a type named `serial` that the
/// user created can't be used for a column. Postgres rejects arrays of a serial type, so
/// `serial[]` is none.
///
/// [`transformColumnDefinition`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_utilcmd.c#L604
pub fn serial_type(type_name: &protobuf::TypeName) -> Option<SerialType> {
    let [name] = type_name.names.as_slice() else {
        return None;
    };
    if type_name.pct_type || !type_name.array_bounds.is_empty() {
        return None;
    }
    match name.string_value()? {
        "smallserial" | "serial2" => Some(SerialType::SmallSerial),
        "serial" | "serial4" => Some(SerialType::Serial),
        "bigserial" | "serial8" => Some(SerialType::BigSerial),
        _ => None,
    }
}

/// Resolves a parser type name and returns its identity plus its SETOF flag. Port of
/// [`LookupTypeNameExtended`], without typmods, which are not checked.
///
/// [`LookupTypeNameExtended`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_type.c#L73
pub fn normalize_type_name(
    catalog: &Catalog,
    name: &protobuf::TypeName,
    search_path: &[String],
) -> (Option<TypeId>, bool) {
    if name.pct_type {
        return (None, name.setof);
    }
    let Some(QualifiedName {
        schema,
        name: type_name,
        ..
    }) = QualifiedName::of(&name.names)
    else {
        return (None, name.setof);
    };
    let Lookup::Found(info) = catalog.type_(schema, type_name, search_path) else {
        return (None, name.setof);
    };
    let mut id = info.id.clone();
    if !name.array_bounds.is_empty() {
        let Some(current) = id.as_ref() else {
            return (None, name.setof);
        };
        let Lookup::Found(info) = catalog.type_by_id(current) else {
            return (None, name.setof);
        };
        id = info.array.clone();
    }
    (id, name.setof)
}

/// Displays a type like [`format_type_be`] does.
///
/// [`format_type_be`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/format_type.c#L343
pub fn format_type(c: &Catalog, ty: &Type) -> Option<String> {
    format_type_with_search_path(c, ty, &[])
}

/// Formats a type using the supplied path to determine whether qualification is needed.
pub fn format_type_with_search_path(
    c: &Catalog,
    ty: &Type,
    search_path: &[String],
) -> Option<String> {
    match ty {
        Type::UnknownLiteral => Some("unknown".into()),
        Type::Record(_) => Some("record".into()),
        Type::Named(id) => format_named(c, id, search_path),
    }
}

/// The most array element types [`format_named`] follows. Postgres has no arrays of arrays,
/// but a snapshot from JSON may have a cycle of element types.
const FORMAT_ELEMENTS_MAX: usize = 16;

/// A name as Postgres writes it in messages: quoted if it is a keyword that isn't unreserved, or
/// wouldn't read back as the same name. Port of [`quote_identifier`], but names that aren't ASCII
/// stay unquoted, see [`NamePosition::needs_quotes`].
///
/// [`quote_identifier`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/ruleutils.c#L13079
fn quote_identifier(name: &str) -> Cow<'_, str> {
    let position = if NamePosition::ColId.needs_quotes(name) {
        NamePosition::ColId
    } else {
        NamePosition::TypeFunctionName
    };
    position.quote(name)
}

/// Port of [`format_type_extended`] without typmods: SQL-standard names for built-in types,
/// and the schema only when the type is not visible on the search path.
///
/// [`format_type_extended`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/format_type.c#L112
fn format_named(c: &Catalog, id: &TypeId, search_path: &[String]) -> Option<String> {
    let mut id = id.clone();
    let mut dimensions = 0;
    let info = loop {
        let Lookup::Found(info) = c.type_by_id(&id) else {
            return None;
        };
        // Postgres names these arrays of fixed storage by their own name.
        let is_vector =
            info.schema == "pg_catalog" && matches!(info.name.as_str(), "int2vector" | "oidvector");
        let Some(element) = info.element.clone().filter(|_| !is_vector) else {
            break info;
        };
        if dimensions == FORMAT_ELEMENTS_MAX {
            tracing::warn!(
                "Type {id:?} is more than {FORMAT_ELEMENTS_MAX} element types deep; the catalog \
                 may have a cycle of array types"
            );
            return None;
        }
        dimensions += 1;
        id = element;
    };
    // Only the types of `pg_catalog` have another name in SQL. The types that are keywords there
    // are written without quotes.
    let standard = match info.name.as_str() {
        _ if info.schema != "pg_catalog" => None,
        "int2" => Some("smallint"),
        "int4" => Some("integer"),
        "int8" => Some("bigint"),
        "varchar" => Some("character varying"),
        "bpchar" => Some("character"),
        "bool" => Some("boolean"),
        "float4" => Some("real"),
        "float8" => Some("double precision"),
        "timetz" => Some("time with time zone"),
        "time" => Some("time without time zone"),
        "timestamptz" => Some("timestamp with time zone"),
        "timestamp" => Some("timestamp without time zone"),
        "varbit" => Some("bit varying"),
        name @ ("bit" | "interval" | "json" | "numeric") => Some(name),
        _ => None,
    };
    let visible = info.schema == "pg_catalog"
        || matches!(c.type_(None, &info.name, search_path), Lookup::Found(visible) if visible.id.as_ref() == Some(&id));
    let mut name = match standard {
        Some(standard) => standard.to_owned(),
        None if visible => quote_identifier(&info.name).into_owned(),
        None => format!(
            "{}.{}",
            quote_identifier(&info.schema),
            quote_identifier(&info.name)
        ),
    };
    name.push_str(&"[]".repeat(dimensions));
    Some(name)
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use super::{format_type, format_type_with_search_path};
    use crate::typing::Type;
    use crate::{Catalog, Snapshot};
    use sqlx::PgPool;

    /// Only a type of `pg_catalog` has the SQL name of a built-in type.
    #[pgls_test_utils::db_test]
    async fn formats_user_types_like_postgres(test_db: PgPool) {
        use sqlx::Executor;
        test_db
            .execute(
                r#"create schema "App"; create type "App".time as (h int);
                   create type public.decimal as (h int); create type public."Mood" as enum ('a');
                   create type public.int4 as enum ('a'); create type public.plain as enum ('a');"#,
            )
            .await
            .unwrap();
        let snapshot = Snapshot::load(&test_db).await.unwrap();
        let catalog = Catalog::from_snapshot(snapshot);
        let path = ["public".to_owned()];
        for (schema, name, qualified, visible) in [
            ("App", "time", r#""App"."time""#, r#""App"."time""#),
            ("public", "decimal", r#"public."decimal""#, r#""decimal""#),
            ("public", "Mood", r#"public."Mood""#, r#""Mood""#),
            ("public", "int4", "public.int4", "public.int4"),
            ("public", "_plain", "public.plain[]", "plain[]"),
        ] {
            let ty = catalog.type_(Some(schema), name, &[]).found().unwrap();
            let ty = Type::Named(ty.id.clone().unwrap());
            assert_eq!(format_type(&catalog, &ty).as_deref(), Some(qualified));
            let name = format_type_with_search_path(&catalog, &ty, &path);
            assert_eq!(name.as_deref(), Some(visible));
        }
    }

    #[pgls_test_utils::db_test]
    async fn formats_postgres_builtin_types(test_db: PgPool) {
        let snapshot = Snapshot::load(&test_db).await.unwrap();
        let catalog = Catalog::from_snapshot(snapshot);
        // Every type of `pg_catalog` has the name that the server gives it.
        let types = &catalog.snapshot().unwrap().types;
        let system_types = types.iter().filter(|ty| ty.schema == "pg_catalog");
        for ty in system_types {
            let id = crate::typing::TypeId::Snapshot(ty.id);
            let name = format_type(&catalog, &Type::Named(id));
            assert_eq!(name.as_deref(), Some(ty.format.as_str()), "{}", ty.name);
        }
        for (oid, expected) in [
            (23, "integer"),
            (18, "\"char\""),
            (20, "bigint"),
            (25, "text"),
            (1184, "timestamp with time zone"),
            (1007, "integer[]"),
        ] {
            assert_eq!(
                format_type(&catalog, &Type::Named(crate::typing::TypeId::Snapshot(oid)))
                    .as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            format_type(&catalog, &Type::UnknownLiteral).as_deref(),
            Some("unknown")
        );
        assert_eq!(
            format_type(&catalog, &Type::Record(vec![])).as_deref(),
            Some("record")
        );
    }
}

/// Port of [`resolveTargetListUnknowns`]: output columns of unknown type become
/// text. Postgres does this for every query except the source of an INSERT and the branches of a
/// set operation, which coerce the unknowns to their target type instead.
///
/// [`resolveTargetListUnknowns`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_target.c#L288
pub fn resolve_unknown_outputs(
    catalog: &Catalog,
    columns: Option<Vec<TypedColumn>>,
) -> Option<Vec<TypedColumn>> {
    let mut columns = columns?;
    if columns
        .iter()
        .any(|column| column.ty == Some(Type::UnknownLiteral))
    {
        let text = catalog.builtin_type("text").map(Type::Named);
        for column in &mut columns {
            if column.ty == Some(Type::UnknownLiteral) {
                column.ty = text.clone();
            }
        }
    }
    Some(columns)
}

#[cfg(test)]
mod serial_tests {
    use super::{SerialType, serial_type};
    use pgls_query::NodeEnum;

    fn column_serial_type(column_type: &str) -> Option<SerialType> {
        let sql = format!("create table t (a {column_type})");
        let Some(NodeEnum::CreateStmt(stmt)) = pgls_query::parse(&sql).unwrap().into_root() else {
            panic!("not a create table: {sql}");
        };
        let Some(NodeEnum::ColumnDef(column)) = &stmt.table_elts[0].node else {
            panic!("not a column: {sql}");
        };
        serial_type(column.type_name.as_ref().unwrap())
    }

    #[test]
    fn serial_types_are_single_unqualified_names() {
        for (column_type, expected) in [
            ("smallserial", SerialType::SmallSerial),
            ("serial2", SerialType::SmallSerial),
            ("serial", SerialType::Serial),
            ("serial4", SerialType::Serial),
            ("SERIAL", SerialType::Serial),
            ("bigserial", SerialType::BigSerial),
            ("serial8", SerialType::BigSerial),
        ] {
            assert_eq!(
                column_serial_type(column_type),
                Some(expected),
                "{column_type}"
            );
        }
        for column_type in [
            "int4",
            "pg_catalog.serial",
            "myschema.bigserial",
            "serial[]",
            "\"Serial\"",
        ] {
            assert_eq!(column_serial_type(column_type), None, "{column_type}");
        }
        assert_eq!(SerialType::SmallSerial.integer_type(), "int2");
        assert_eq!(SerialType::Serial.integer_type(), "int4");
        assert_eq!(SerialType::BigSerial.integer_type(), "int8");
    }
}
