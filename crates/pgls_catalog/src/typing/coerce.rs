//! Whether a value of one type can become another: Postgres' coercion rules.

use crate::CastMethod;
use crate::Catalog;
use crate::typing::types::{
    array_element, base_type, info, is_array, lookup_builtin, type_category,
};
use crate::typing::{CoercionContext, Decision, Polymorphic, Type, TypeId};
use crate::{Lookup, TypeKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoercionPathway {
    RelabelType,
    Func,
    ArrayCoerce,
    CoerceViaIo,
}

/// How a value of `source` becomes a `target` in `context`: binary, through a cast function,
/// through I/O, or as an array element by element. Port of [`find_coercion_pathway`], which
/// falls back to I/O in [`CoercionContext::Plpgsql`].
///
/// [`find_coercion_pathway`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L3156
pub(crate) fn find_coercion_pathway(
    c: &Catalog,
    source: &TypeId,
    target: &TypeId,
    context: CoercionContext,
) -> Decision<Option<CoercionPathway>> {
    match find_cast_pathway(c, source, target, context) {
        Decision::Known(None) if context == CoercionContext::Plpgsql => {
            Decision::Known(Some(CoercionPathway::CoerceViaIo))
        }
        pathway => pathway,
    }
}

/// [`find_coercion_pathway`] without its fallback to I/O in PL/pgSQL.
fn find_cast_pathway(
    c: &Catalog,
    source: &TypeId,
    target: &TypeId,
    context: CoercionContext,
) -> Decision<Option<CoercionPathway>> {
    let source = match base_type(c, source) {
        Decision::Known(id) => id,
        Decision::Unknown => return Decision::Unknown,
    };
    let target = match base_type(c, target) {
        Decision::Known(id) => id,
        Decision::Unknown => return Decision::Unknown,
    };
    if source == target {
        return Decision::Known(Some(CoercionPathway::RelabelType));
    }
    match c.cast(&source, &target) {
        Lookup::Found(cast) => {
            if context < cast.context {
                return Decision::Known(None);
            }
            return Decision::Known(Some(match cast.method {
                CastMethod::Function => CoercionPathway::Func,
                CastMethod::InputOutput => CoercionPathway::CoerceViaIo,
                CastMethod::Binary => CoercionPathway::RelabelType,
            }));
        }
        Lookup::Unknown => return Decision::Unknown,
        Lookup::Missing => {}
    }
    // Derive array coercions only for true arrays, identified by `element` metadata. Postgres
    // never derives them for `oidvector` and `int2vector` targets.
    let vector_target = match (
        is_named(c, &target, "oidvector"),
        is_named(c, &target, "int2vector"),
    ) {
        (Decision::Known(oidvector), Decision::Known(int2vector)) => oidvector || int2vector,
        _ => return Decision::Unknown,
    };
    match (array_element(c, &source), array_element(c, &target)) {
        _ if vector_target => {}
        (Decision::Known(Some(se)), Decision::Known(Some(te))) => {
            match find_coercion_pathway(c, &se, &te, context) {
                Decision::Known(Some(_)) => {
                    return Decision::Known(Some(CoercionPathway::ArrayCoerce));
                }
                Decision::Unknown => return Decision::Unknown,
                Decision::Known(None) => {}
            }
        }
        (Decision::Unknown, _) | (_, Decision::Unknown) => return Decision::Unknown,
        _ => {}
    }
    let sc = type_category(c, &source);
    let tc = type_category(c, &target);
    match (sc, tc) {
        (Decision::Known(_), Decision::Known(('S', _))) if context != CoercionContext::Implicit => {
            Decision::Known(Some(CoercionPathway::CoerceViaIo))
        }
        (Decision::Known(('S', _)), Decision::Known(_)) if context == CoercionContext::Explicit => {
            Decision::Known(Some(CoercionPathway::CoerceViaIo))
        }
        (Decision::Known(_), Decision::Known(_)) => Decision::Known(None),
        _ => Decision::Unknown,
    }
}

fn is_named(c: &Catalog, id: &TypeId, name: &str) -> Decision<bool> {
    lookup_builtin(c, name).map(|expected| expected.as_ref() == Some(id))
}
fn target_pseudo(c: &Catalog, id: &TypeId) -> Decision<Option<Polymorphic>> {
    let t = match info(c, id) {
        Decision::Known(t) => t,
        Decision::Unknown => return Decision::Unknown,
    };
    match t.kind {
        Some(TypeKind::Pseudo) => {}
        Some(_) => return Decision::Known(None),
        None => return Decision::Unknown,
    }
    for p in Polymorphic::ALL {
        match is_named(c, id, p.name()) {
            Decision::Known(true) => return Decision::Known(Some(p)),
            Decision::Known(false) => {}
            Decision::Unknown => return Decision::Unknown,
        }
    }
    // Other pseudotypes require semantics outside the scalar coercion model.
    Decision::Unknown
}

/// Port of [`can_coerce_type`] for a single input. Polymorphic targets are checked by
/// [`crate::typing::check_generic_type_consistency`] instead.
///
/// [`can_coerce_type`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L557
pub fn can_coerce(
    c: &Catalog,
    from: &Type,
    to: &TypeId,
    context: CoercionContext,
) -> Decision<bool> {
    if matches!(from, Type::UnknownLiteral) {
        return match is_named(c, to, "internal") {
            Decision::Known(true) => Decision::Known(false),
            Decision::Known(false) => Decision::Known(true),
            Decision::Unknown => Decision::Unknown,
        };
    }
    // Anonymous rows convert to composite types at runtime, and to string types through I/O
    // conversion. Neither is modelled.
    if let Type::Record(_) = from {
        return match is_named(c, to, "record") {
            Decision::Known(true) => Decision::Known(true),
            _ => Decision::Unknown,
        };
    }
    let Type::Named(source) = from else {
        unreachable!()
    };
    if source == to {
        return Decision::Known(true);
    }
    match (is_named(c, source, "internal"), is_named(c, to, "internal")) {
        (Decision::Known(true), _) | (_, Decision::Known(true)) => return Decision::Known(false),
        (Decision::Unknown, _) | (_, Decision::Unknown) => return Decision::Unknown,
        _ => {}
    }
    // `ISCOMPLEX` also holds for domains over composite types, which are not followed here.
    // No cast targets `record`, so any other type can't be coerced to it.
    match is_named(c, to, "record") {
        Decision::Known(true) => {
            return match info(c, source) {
                Decision::Known(t) => match t.kind {
                    Some(TypeKind::Composite) => Decision::Known(true),
                    Some(TypeKind::Domain) | Some(TypeKind::Pseudo) | None => Decision::Unknown,
                    Some(_) => Decision::Known(false),
                },
                Decision::Unknown => Decision::Unknown,
            };
        }
        Decision::Unknown => return Decision::Unknown,
        Decision::Known(false) => {}
    }
    match target_pseudo(c, to) {
        Decision::Unknown => return Decision::Unknown,
        Decision::Known(Some(p)) => {
            return if p == Polymorphic::Any {
                Decision::Known(true)
            } else {
                Decision::Unknown
            };
        }
        Decision::Known(None) => {}
    }
    match find_coercion_pathway(c, source, to, context) {
        Decision::Known(Some(_)) => Decision::Known(true),
        Decision::Known(None) => row_coercion(c, source, to),
        Decision::Unknown => Decision::Unknown,
    }
}

/// `can_coerce_type` also accepts a `record` for a composite type, which is checked at
/// runtime, and a composite type for a composite type it inherits from. Neither is modelled,
/// so both are unknown.
fn row_coercion(c: &Catalog, source: &TypeId, target: &TypeId) -> Decision<bool> {
    let (source, target) = match (info(c, source), info(c, target)) {
        (Decision::Known(source), Decision::Known(target)) => (source, target),
        _ => return Decision::Unknown,
    };
    match (source.kind, target.kind) {
        (Some(TypeKind::Pseudo), _) | (_, Some(TypeKind::Pseudo)) => Decision::Unknown,
        (Some(TypeKind::Composite), Some(TypeKind::Composite)) => Decision::Unknown,
        (Some(_), Some(_)) => Decision::Known(false),
        _ => Decision::Unknown,
    }
}

/// How PL/pgSQL converts a value that it assigns, see [`plpgsql_conversion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlConversion {
    /// The value keeps its type, or its type is binary coercible to the target.
    None,
    /// Through a cast function, or element by element for an array.
    Cast,
    /// Through text: the output function of the value's type, then the input function of the
    /// target. `fails` if the input function certainly rejects every text the output writes.
    Text { fails: bool },
}

/// How PL/pgSQL converts a value of `source` when it assigns it to a variable of type `target`.
/// An assignment `x := value` coerces the value in [`CoercionContext::Plpgsql`]
/// ([`transformPLAssignStmt`]); `INTO`, `FOR` loops and `RETURN` cast it like an assignment, or
/// else through text ([`get_cast_hashentry`]). Both convert a value with no assignment cast
/// through text, which fails when it runs if the target's input function rejects the text.
///
/// Unknown for unknown literals, and between composite types and records, which PL/pgSQL
/// converts field by field.
///
/// [`transformPLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783
/// [`get_cast_hashentry`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942
pub fn plpgsql_conversion(
    c: &Catalog,
    source: &Type,
    target: &TypeId,
) -> Decision<PlpgsqlConversion> {
    let target_form = match TextForm::of(c, target) {
        Decision::Known(form) => form,
        Decision::Unknown => return Decision::Unknown,
    };
    let (source, source_form) = match source {
        Type::Named(source) if source == target => {
            return Decision::Known(PlpgsqlConversion::None);
        }
        Type::Named(source) => match TextForm::of(c, source) {
            Decision::Known(form) => (source, form),
            Decision::Unknown => return Decision::Unknown,
        },
        // An anonymous row has no cast but to composite types and `record`.
        Type::Record(_) if target_form != Some(TextForm::Composite) => {
            return match info(c, target) {
                Decision::Known(t) if t.kind != Some(TypeKind::Pseudo) => {
                    Decision::Known(PlpgsqlConversion::Text {
                        fails: TextForm::Composite.never_parses_as(target_form),
                    })
                }
                _ => Decision::Unknown,
            };
        }
        Type::Record(_) | Type::UnknownLiteral => return Decision::Unknown,
    };
    if source_form == Some(TextForm::Composite) && target_form == Some(TextForm::Composite) {
        return Decision::Unknown;
    }
    let pseudo = |id| info(c, id).map(|t| t.kind == Some(TypeKind::Pseudo));
    match (pseudo(source), pseudo(target)) {
        (Decision::Known(false), Decision::Known(false)) => {}
        _ => return Decision::Unknown,
    }
    match find_coercion_pathway(c, source, target, CoercionContext::Plpgsql) {
        Decision::Known(Some(CoercionPathway::RelabelType)) => {
            Decision::Known(PlpgsqlConversion::None)
        }
        Decision::Known(Some(CoercionPathway::Func | CoercionPathway::ArrayCoerce)) => {
            Decision::Known(PlpgsqlConversion::Cast)
        }
        Decision::Known(Some(CoercionPathway::CoerceViaIo)) => {
            Decision::Known(PlpgsqlConversion::Text {
                fails: source_form.is_some_and(|form| form.never_parses_as(target_form)),
            })
        }
        Decision::Known(None) | Decision::Unknown => Decision::Unknown,
    }
}

/// What the text of a value looks like, for the types whose text the input functions of others
/// certainly reject, see [`TextForm::never_parses_as`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextForm {
    /// `(...)`, by [`record_out`].
    ///
    /// [`record_out`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/rowtypes.c#L329
    Composite,
    /// `{...}`, or `[1:2]={...}` with bounds, by [`array_out`].
    ///
    /// [`array_out`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/arrayfuncs.c#L1016
    Array,
    /// `t` or `f`: `bool`.
    Boolean,
    /// Digits with an optional sign: `int2`, `int4`, `int8` and `oid`.
    Integer,
    /// A number with an optional fraction and exponent, `NaN` or `Infinity`: `float4`, `float8`
    /// and `numeric`.
    Decimal,
    /// A date in any `DateStyle`, or `infinity`: `date`, `timestamp` and `timestamptz`.
    Date,
    /// `hh:mm:ss` with an optional zone: `time` and `timetz`.
    Time,
    /// Hex digits in groups joined by `-`: `uuid`.
    Uuid,
}

impl TextForm {
    /// The form of the text of the values of `id`, of its base type for a domain. `None` for the
    /// other types.
    fn of(c: &Catalog, id: &TypeId) -> Decision<Option<Self>> {
        let t = match base_type(c, id).map(|base| info(c, &base)) {
            Decision::Known(Decision::Known(t)) => t,
            _ => return Decision::Unknown,
        };
        let form = match t.kind {
            Some(TypeKind::Composite) => Some(Self::Composite),
            Some(TypeKind::Base) if t.schema == "pg_catalog" => match t.name.as_str() {
                // Their output separates the elements with spaces.
                "int2vector" | "oidvector" => None,
                _ if t.element.is_some() => Some(Self::Array),
                "bool" => Some(Self::Boolean),
                "int2" | "int4" | "int8" | "oid" => Some(Self::Integer),
                "float4" | "float8" | "numeric" => Some(Self::Decimal),
                "date" | "timestamp" | "timestamptz" => Some(Self::Date),
                "time" | "timetz" => Some(Self::Time),
                "uuid" => Some(Self::Uuid),
                _ => None,
            },
            Some(TypeKind::Base) if t.element.is_some() => Some(Self::Array),
            Some(_) => None,
            None => return Decision::Unknown,
        };
        Decision::Known(form)
    }

    /// Whether the input function of the types of `target` rejects every text of this form:
    ///
    /// - [`record_in`] and [`array_in`] want a `(`, and a `{` or `[`, after spaces;
    /// - integers ([`pg_strtoint32_safe`]) a sign and digits, so no date, time or uuid either;
    /// - [`numeric_in`] and [`float8in_internal`] also take `NaN` and `Infinity`, so a date may
    ///   parse, and an integer does;
    /// - [`parse_bool_with_len`] also takes `1` and `0`, so numbers may parse.
    ///
    /// [`record_in`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/rowtypes.c#L74
    /// [`array_in`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/arrayfuncs.c#L179
    /// [`pg_strtoint32_safe`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/numutils.c#L389
    /// [`numeric_in`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/numeric.c#L637
    /// [`float8in_internal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/float.c#L395
    /// [`parse_bool_with_len`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/bool.c#L37
    fn never_parses_as(self, target: Option<Self>) -> bool {
        match target {
            Some(Self::Composite) => self != Self::Composite,
            Some(Self::Array) => self != Self::Array,
            Some(Self::Integer) => !matches!(self, Self::Integer | Self::Decimal),
            Some(Self::Decimal) => !matches!(self, Self::Integer | Self::Decimal | Self::Date),
            Some(Self::Boolean) => !matches!(self, Self::Boolean | Self::Integer | Self::Decimal),
            Some(Self::Date | Self::Time | Self::Uuid) | None => false,
        }
    }
}

/// Port of [`IsBinaryCoercible`], which [`IsBinaryCoercibleWithCast`] implements since
/// Postgres 16.
///
/// [`IsBinaryCoercible`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L3033
/// [`IsBinaryCoercibleWithCast`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L3048
pub fn is_binary_coercible(c: &Catalog, source: &TypeId, target: &TypeId) -> Decision<bool> {
    if source == target {
        return Decision::Known(true);
    }
    let source = match base_type(c, source) {
        Decision::Known(id) => id,
        Decision::Unknown => return Decision::Unknown,
    };
    if source == *target {
        return Decision::Known(true);
    }
    match target_pseudo(c, target) {
        Decision::Unknown => return Decision::Unknown,
        Decision::Known(Some(p)) => {
            let has_kind = |kind| info(c, &source).map(|t| t.kind == Some(kind));
            return match p {
                Polymorphic::Any | Polymorphic::AnyElement | Polymorphic::AnyCompatible => {
                    Decision::Known(true)
                }
                Polymorphic::AnyArray | Polymorphic::AnyCompatibleArray => is_array(c, &source),
                Polymorphic::AnyNonArray | Polymorphic::AnyCompatibleNonArray => {
                    is_array(c, &source).map(|array| !array)
                }
                Polymorphic::AnyEnum => has_kind(TypeKind::Enum),
                Polymorphic::AnyRange | Polymorphic::AnyCompatibleRange => {
                    has_kind(TypeKind::Range)
                }
                Polymorphic::AnyMultirange | Polymorphic::AnyCompatibleMultirange => {
                    has_kind(TypeKind::Multirange)
                }
            };
        }
        Decision::Known(None) => {}
    }
    match is_named(c, target, "record") {
        Decision::Known(true) => match info(c, &source) {
            Decision::Known(t) => return Decision::Known(t.kind == Some(TypeKind::Composite)),
            Decision::Unknown => return Decision::Unknown,
        },
        Decision::Unknown => return Decision::Unknown,
        Decision::Known(false) => {}
    }
    c.cast(&source, target).into_decision().map(|cast| {
        cast.is_some_and(|cast| {
            cast.method == CastMethod::Binary && cast.context == CoercionContext::Implicit
        })
    })
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use super::*;
    use crate::{Catalog, Snapshot};
    use sqlx::PgPool;
    use std::sync::Arc;

    /// How PL/pgSQL converts values, by `pg_type` OID: through text where no assignment cast
    /// exists, which certainly fails for these targets.
    #[pgls_test_utils::db_test]
    async fn plpgsql_conversions(test_db: PgPool) {
        let snapshot = Arc::new(Snapshot::load(&test_db).await.unwrap());
        let catalog = Catalog::from_snapshot(snapshot);
        let named = |oid| Type::Named(TypeId::Snapshot(oid));
        let convert =
            |source: Type, target| plpgsql_conversion(&catalog, &source, &TypeId::Snapshot(target));
        let (bool_, int4, int8, text, numeric, varchar, date, int4_array, uuid) =
            (16, 23, 20, 25, 1700, 1043, 1082, 1007, 2950);
        let fails = |fails| Decision::Known(PlpgsqlConversion::Text { fails });
        assert_eq!(
            convert(named(int4), int4),
            Decision::Known(PlpgsqlConversion::None)
        );
        assert_eq!(
            convert(named(varchar), text),
            Decision::Known(PlpgsqlConversion::None)
        );
        assert_eq!(
            convert(named(int4), numeric),
            Decision::Known(PlpgsqlConversion::Cast)
        );
        assert_eq!(
            convert(named(int8), int4),
            Decision::Known(PlpgsqlConversion::Cast)
        );
        // `bool` to `int4` is an explicit cast only: `t` and `f` aren't integers.
        assert_eq!(convert(named(bool_), int4), fails(true));
        // `1` and `0` are booleans.
        assert_eq!(convert(named(int4), bool_), fails(false));
        assert_eq!(convert(named(text), int4), fails(false));
        assert_eq!(convert(named(date), int4), fails(true));
        // `infinity` is a number.
        assert_eq!(convert(named(date), numeric), fails(false));
        assert_eq!(convert(named(uuid), int4), fails(true));
        assert_eq!(convert(named(int4), int4_array), fails(true));
        assert_eq!(convert(named(int4_array), int4), fails(true));
        assert_eq!(convert(Type::Record(Vec::new()), int4), fails(true));
        assert_eq!(convert(Type::Record(Vec::new()), text), fails(false));
        assert_eq!(convert(Type::UnknownLiteral, int4), Decision::Unknown);
    }

    #[pgls_test_utils::db_test]
    async fn postgres_cast_pathways(test_db: PgPool) {
        let snapshot = Arc::new(Snapshot::load(&test_db).await.unwrap());
        let catalog = Catalog::from_snapshot(snapshot);
        let int4 = TypeId::Snapshot(23);
        let int8 = TypeId::Snapshot(20);
        let text = TypeId::Snapshot(25);
        assert_eq!(
            find_coercion_pathway(&catalog, &int4, &int8, CoercionContext::Implicit),
            Decision::Known(Some(CoercionPathway::Func))
        );
        assert_eq!(
            can_coerce(
                &catalog,
                &Type::Named(text.clone()),
                &int4,
                CoercionContext::Assignment
            ),
            Decision::Known(false)
        );
        assert_eq!(
            can_coerce(
                &catalog,
                &Type::Named(text.clone()),
                &int4,
                CoercionContext::Explicit
            ),
            Decision::Known(true)
        );
        assert_eq!(
            can_coerce(
                &catalog,
                &Type::UnknownLiteral,
                &int4,
                CoercionContext::Implicit
            ),
            Decision::Known(true)
        );
        assert_eq!(
            is_binary_coercible(&catalog, &int4, &int4),
            Decision::Known(true)
        );
        assert_eq!(
            find_coercion_pathway(
                &catalog,
                &TypeId::Snapshot(1007),
                &TypeId::Snapshot(1016),
                CoercionContext::Implicit
            ),
            Decision::Known(Some(CoercionPathway::ArrayCoerce))
        );
        assert_eq!(
            find_coercion_pathway(
                &catalog,
                &text,
                &TypeId::Snapshot(1043),
                CoercionContext::Assignment
            ),
            Decision::Known(Some(CoercionPathway::RelabelType))
        );
        assert_eq!(
            can_coerce(
                &catalog,
                &Type::Named(TypeId::Snapshot(114)),
                &TypeId::Snapshot(3802),
                CoercionContext::Explicit
            ),
            Decision::Known(true)
        );
        assert_eq!(
            can_coerce(
                &catalog,
                &Type::Named(int4),
                &TypeId::Snapshot(16),
                CoercionContext::Explicit
            ),
            Decision::Known(true)
        );
    }
}
