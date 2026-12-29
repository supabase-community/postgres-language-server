use crate::OperatorInfo;

/// A stable identity for a database or file-created type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeId {
    /// A type from the database snapshot, by oid.
    Snapshot(i64),
    /// A synthetic type created by the current file.
    File(u64),
}

/// The built-in types, and their arrays, that an implicit or assignment cast with a function
/// that isn't `IMMUTABLE` converts from or to: `date`, `time`, `timestamp`, `timestamptz` and
/// `timetz` (the time zone), `money` (`lc_monetary`) and `regclass` (the search path). Found in
/// `pg_cast` on Postgres 15 and 18, by the oids of `pg_type.dat`.
const TYPES_WITH_MUTABLE_CASTS_OIDS: &[i64] = &[
    790, 791, // money
    1082, 1182, // date
    1083, 1183, // time
    1114, 1115, // timestamp
    1184, 1185, // timestamptz
    1266, 1270, // timetz
    2205, 2210, // regclass
];

/// Objects with an oid below `FirstNormalObjectId` come with Postgres.
///
/// [`FirstNormalObjectId`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/access/transam.h#L197
const FIRST_NORMAL_OBJECT_ID: i64 = 16384;

impl TypeId {
    /// Whether the type comes with Postgres.
    pub fn is_builtin(&self) -> bool {
        matches!(self, Self::Snapshot(oid) if (1..FIRST_NORMAL_OBJECT_ID).contains(oid))
    }

    /// Whether Postgres may convert a value from or to the type with a function that isn't
    /// `IMMUTABLE` without a cast in the query: in the arguments of a call or an operator, or
    /// when it assigns a value. True for the types of [`TYPES_WITH_MUTABLE_CASTS_OIDS`] and for
    /// those that don't come with Postgres, like domains, whose casts aren't known.
    pub fn may_cast_mutably(&self) -> bool {
        match self {
            Self::Snapshot(oid) => {
                !self.is_builtin() || TYPES_WITH_MUTABLE_CASTS_OIDS.contains(oid)
            }
            Self::File(_) => true,
        }
    }
}

/// A known SQL type value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    /// A named database type.
    Named(TypeId),
    /// Postgres' unresolved literal type.
    UnknownLiteral,
    /// An anonymous row.
    Record(Vec<TypedColumn>),
}

/// A named or unnamed typed output column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedColumn {
    pub name: String,
    pub ty: Option<Type>,
}

/// A result that may not be known statically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision<T> {
    Known(T),
    Unknown,
}

impl<T> Decision<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Decision<U> {
        match self {
            Decision::Known(value) => Decision::Known(f(value)),
            Decision::Unknown => Decision::Unknown,
        }
    }
}

/// A candidate selection result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection<T> {
    Match(T),
    NoMatch,
    Ambiguous,
    Unknown,
}

/// The context of a coercion, in Postgres' order: a cast applies in its own context and the
/// ones after it ([`CoercionContext`], [`CoercionCodes`] of `pg_cast.castcontext`).
///
/// [`CoercionContext`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/nodes/primnodes.h#L731
/// [`CoercionCodes`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/catalog/pg_cast.h#L75
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoercionContext {
    Implicit,
    Assignment,
    /// A PL/pgSQL assignment: an assignment cast, or else through the types' text. No cast has
    /// this context.
    Plpgsql,
    Explicit,
}

/// A selected function and its resolved result type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFunction {
    /// Shared with the catalog.
    pub function: std::sync::Arc<crate::FunctionInfo>,
    pub result: Option<Type>,
    /// The type each argument of the call is coerced to, in the order of the call's arguments,
    /// with polymorphic parameter types resolved from the arguments. `None` where it is unknown,
    /// like for `"any"`.
    pub arguments: Vec<Option<Type>>,
}

/// A selected operator and its resolved result type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOperator {
    pub operator: OperatorInfo,
    pub result: Option<Type>,
}

/// An argument supplied to a function call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArg {
    pub ty: Option<Type>,
    pub name: Option<String>,
}
