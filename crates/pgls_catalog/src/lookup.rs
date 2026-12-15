//! The results of the lookups that name resolution makes against the [`crate::Catalog`].

use std::borrow::Cow;

use crate::Behavior;
use crate::Catalog;
use crate::typing::{CoercionContext, Decision, Type, TypeId, TypedColumn, format_type};
use crate::{Generated, Identity};

/// The result of a catalog lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup<T> {
    /// The object exists.
    Found(T),
    /// The object certainly does not exist.
    Missing,
    /// We can't tell, e.g. because the file ran statements the catalog can't model (`DO` blocks,
    /// `CREATE EXTENSION`, ...), or because there is no database snapshot. Never report these.
    Unknown,
}

impl<T> Lookup<T> {
    pub fn found(self) -> Option<T> {
        match self {
            Lookup::Found(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Lookup::Missing)
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Lookup<U> {
        match self {
            Lookup::Found(value) => Lookup::Found(f(value)),
            Lookup::Missing => Lookup::Missing,
            Lookup::Unknown => Lookup::Unknown,
        }
    }

    /// The object, `None` if it certainly does not exist, and unknown if we can't tell.
    pub fn into_decision(self) -> Decision<Option<T>> {
        match self {
            Lookup::Found(value) => Decision::Known(Some(value)),
            Lookup::Missing => Decision::Known(None),
            Lookup::Unknown => Decision::Unknown,
        }
    }
}

/// Where the definition of an object comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The object comes from the database snapshot and was not changed by the current file.
    Database,
    /// The object was created or changed by a statement earlier in the current file.
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    Table,
    PartitionedTable,
    View,
    MaterializedView,
    ForeignTable,
    Other,
}

impl RelationKind {
    /// The kind as a noun with its article, e.g. "a view", for diagnostic messages.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Table => "a table",
            Self::PartitionedTable => "a partitioned table",
            Self::View => "a view",
            Self::MaterializedView => "a materialized view",
            Self::ForeignTable => "a foreign table",
            Self::Other => "a relation",
        }
    }
}

/// What a name of the namespace of relations (`pg_class`) names. Relations, indexes and
/// composite types share their names in a schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassKind {
    Relation(RelationKind),
    Index,
    /// A composite type, or a relation that only its row type is known of.
    CompositeType,
}

impl ClassKind {
    /// The kind as a noun with its article, e.g. "an index", for diagnostic messages.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Relation(kind) => kind.noun(),
            Self::Index => "an index",
            Self::CompositeType => "a composite type",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// The type name, if known (e.g. `int4`, `text`, `public.my_enum`).
    pub type_name: Option<String>,
    /// Resolved type identity, when available.
    pub ty: Option<Type>,
    /// Whether the column of a table is a generated column. [`Generated::No`] also when that is
    /// not known, and for the columns of anything but tables.
    pub generated: Generated,
    /// Whether the column of a table is an identity column. [`Identity::No`] also when that is
    /// not known, and for the columns of anything but tables.
    pub identity: Identity,
}

impl ColumnInfo {
    /// A column with what any relation's column has; the properties of table columns, like
    /// [`ColumnInfo::generated`], take their defaults.
    pub fn new(name: impl Into<String>, type_name: Option<String>, ty: Option<Type>) -> Self {
        ColumnInfo {
            name: name.into(),
            type_name,
            ty,
            generated: Generated::No,
            identity: Identity::No,
        }
    }
}

impl From<ColumnInfo> for TypedColumn {
    fn from(column: ColumnInfo) -> Self {
        TypedColumn {
            name: column.name,
            ty: column.ty,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationInfo {
    pub schema: String,
    pub name: String,
    pub kind: RelationKind,
    /// `None` when the column set is not known, e.g. a view whose select list could not be derived.
    pub columns: Option<Vec<ColumnInfo>>,
    pub origin: Origin,
}

impl RelationInfo {
    /// The row type of the relation, whose attributes are its columns, without a type identity:
    /// the catalog gives it one when it defines the relation.
    pub fn row_type(&self) -> TypeInfo {
        TypeInfo {
            schema: self.schema.clone(),
            name: self.name.clone(),
            attributes: self.columns.clone(),
            origin: self.origin,
            id: None,
            kind: Some(crate::TypeKind::Composite),
            category: Some('C'),
            preferred: Some(false),
            element: None,
            array: None,
            base: None,
            relation: None,
        }
    }

    /// The column with the name. [`Lookup::Unknown`] if the columns of the relation aren't known.
    pub fn column(&self, name: &str) -> Lookup<&ColumnInfo> {
        let Some(columns) = &self.columns else {
            return Lookup::Unknown;
        };
        match columns.iter().find(|column| column.name == name) {
            Some(column) => Lookup::Found(column),
            None => Lookup::Missing,
        }
    }

    /// Whether Postgres certainly rejects `ALTER TABLE self INHERIT parent`: a partitioned table
    /// can't change its inheritance ([`ATPrepAddInherit`]), the parent must be a table or foreign
    /// table that isn't partitioned ([`ATExecAddInherit`]), and the table must have each column of
    /// the parent, with the same type ([`MergeAttributesIntoExisting`]). Columns whose type isn't
    /// known aren't compared. The other checks, like those of collations, `NOT NULL`, generated
    /// columns, constraints and partitions, aren't modelled.
    ///
    /// [`ATPrepAddInherit`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L17281
    /// [`ATExecAddInherit`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L17303
    /// [`MergeAttributesIntoExisting`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/tablecmds.c#L17542
    pub(crate) fn rejects_parent(&self, parent: &RelationInfo) -> bool {
        if self.kind == RelationKind::PartitionedTable
            || !matches!(
                parent.kind,
                RelationKind::Table | RelationKind::ForeignTable
            )
        {
            return true;
        }
        let (Some(columns), Some(parent_columns)) = (&self.columns, &parent.columns) else {
            return false;
        };
        parent_columns.iter().any(|parent_column| {
            match columns
                .iter()
                .find(|column| column.name == parent_column.name)
            {
                Some(column) => matches!(
                    (&column.ty, &parent_column.ty),
                    (Some(ty), Some(parent_ty)) if ty != parent_ty
                ),
                None => true,
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    /// The schema of the index, which is always the schema of its table.
    pub schema: String,
    pub name: String,
    /// The table or materialized view the index is on.
    pub table: String,
    /// The columns of the table that the index uses, in its keys, expressions or predicate.
    /// `None` if we don't know them, like for an index the file created with a name in an
    /// expression that the catalog can't resolve.
    pub columns: Option<Vec<String>>,
    pub origin: Origin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Function,
    Aggregate,
    Window,
    Procedure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionInfo {
    pub schema: String,
    pub name: String,
    pub kind: FunctionKind,
    /// Number of input arguments without a default.
    pub min_args: usize,
    /// Maximum number of input arguments. `None` for variadic functions.
    pub max_args: Option<usize>,
    pub returns_set: bool,
    /// Output columns when the function returns a relation or composite type
    /// (what `select * from fn()` yields). `None` when unknown or scalar.
    pub return_columns: Option<Vec<ColumnInfo>>,
    /// `pg_proc.provolatile`. `None` when unknown, e.g. for aggregates the file creates.
    pub volatility: Option<Behavior>,
    pub origin: Origin,
    /// `pg_proc.oid` of a function from the database snapshot, also after the file altered,
    /// renamed or moved it. `None` for functions the file created or replaced.
    pub id: Option<i64>,
    /// Complete typing signature when available.
    pub signature: Option<FunctionSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeInfo {
    pub schema: String,
    pub name: String,
    /// Attributes for composite types (including table row types), `None` otherwise or when unknown.
    pub attributes: Option<Vec<ColumnInfo>>,
    pub origin: Origin,
    /// Database identity.
    pub id: Option<TypeId>,
    /// pg_type.typtype.
    pub kind: Option<TypeKind>,
    /// pg_type.typcategory.
    pub category: Option<char>,
    /// Whether this type is preferred in its category.
    pub preferred: Option<bool>,
    /// Element type for true arrays only.
    pub element: Option<TypeId>,
    /// Associated array type.
    pub array: Option<TypeId>,
    /// Base type for domains.
    pub base: Option<TypeId>,
    /// Relation identity for composite types.
    pub relation: Option<i64>,
}

// ----- facts for typing -----

/// Candidate objects visible to a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates<T> {
    pub items: Vec<T>,
    pub complete: bool,
}

/// pg_type.typtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    Base,
    Composite,
    Domain,
    Enum,
    Pseudo,
    Range,
    Multirange,
}

/// Operator arity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorKind {
    Prefix,
    Infix,
}

/// The mode of a function argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionArgumentMode {
    In,
    InOut,
    Variadic,
    /// An output argument (`OUT`, or `TABLE` of a function). `CALL` passes an argument for it
    /// too.
    Out,
}

impl FunctionArgumentMode {
    /// Whether a function call passes an argument for it.
    pub fn is_input(self) -> bool {
        matches!(self, Self::In | Self::InOut | Self::Variadic)
    }

    /// Whether the function returns it.
    pub fn is_output(self) -> bool {
        matches!(self, Self::InOut | Self::Out)
    }

    /// Whether a call of a function, or of a procedure, passes an argument for it. `CALL`
    /// passes the output arguments of procedures too ([`FuncnameGetCandidates`] with
    /// `include_out_arguments`).
    ///
    /// [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1272
    pub fn is_call_argument(self, procedure: bool) -> bool {
        self.is_input() || (procedure && self == Self::Out)
    }
}

/// An argument of a function's call signature: its input arguments, and for procedures also its
/// output arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionArgument {
    pub name: Option<String>,
    pub ty: Option<TypeId>,
    pub mode: FunctionArgumentMode,
}

/// The typing-relevant function definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSignature {
    pub arguments: Vec<FunctionArgument>,
    /// The output arguments of a function that `arguments` leaves out, with their position among
    /// all of its arguments. Empty for procedures, whose output arguments are in `arguments`.
    pub output_arguments: Vec<(usize, FunctionArgument)>,
    pub input_defaults: usize,
    pub variadic_element: Option<TypeId>,
    pub return_type: Option<TypeId>,
    pub returns_set: bool,
}

impl FunctionSignature {
    /// The arguments that a call matches. `CALL` passes an argument for every output argument,
    /// so it matches the output arguments of functions too, which it then rejects as not being
    /// procedures ([`FuncnameGetCandidates`] with `include_out_arguments`, which uses
    /// `proallargtypes`).
    ///
    /// [`FuncnameGetCandidates`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L1272
    pub fn call_arguments(&self, include_out_arguments: bool) -> Cow<'_, [FunctionArgument]> {
        if !include_out_arguments || self.output_arguments.is_empty() {
            return Cow::Borrowed(&self.arguments);
        }
        let mut all = self.arguments.clone();
        for (position, argument) in &self.output_arguments {
            all.insert((*position).min(all.len()), argument.clone());
        }
        Cow::Owned(all)
    }

    /// The arguments as `pg_get_function_arguments` writes them, like `IN msg text, INOUT n
    /// integer` for a procedure, without their defaults, which the catalog doesn't keep. Port of
    /// [`print_function_arguments`]. The columns of `RETURNS TABLE` are written as output
    /// arguments: the signature doesn't tell them apart. `None` without arguments, or if the
    /// type of one is unknown.
    ///
    /// [`print_function_arguments`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/ruleutils.c#L3300
    pub(crate) fn arguments_text(&self, c: &Catalog, procedure: bool) -> Option<String> {
        let mut text = String::new();
        for argument in self.call_arguments(true).iter() {
            if !text.is_empty() {
                text.push_str(", ");
            }
            text.push_str(match argument.mode {
                FunctionArgumentMode::In if procedure => "IN ",
                FunctionArgumentMode::In => "",
                FunctionArgumentMode::InOut => "INOUT ",
                FunctionArgumentMode::Out => "OUT ",
                FunctionArgumentMode::Variadic => "VARIADIC ",
            });
            if let Some(name) = &argument.name {
                text.push_str(name);
                text.push(' ');
            }
            text.push_str(&format_type(c, &Type::Named(argument.ty.clone()?))?);
        }
        (!text.is_empty()).then_some(text)
    }

    /// The result of a function as `pg_get_function_result` writes it, like `SETOF text`. Port
    /// of [`print_function_rettype`], with the result type that output arguments give a function
    /// ([`interpret_function_parameter_list`]): the type of the only one, or else `record`.
    /// `None` for a procedure, which has none, or if the type is unknown.
    ///
    /// [`print_function_rettype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/ruleutils.c#L3262
    /// [`interpret_function_parameter_list`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/functioncmds.c#L475
    pub(crate) fn result_text(&self, c: &Catalog, procedure: bool) -> Option<String> {
        if procedure {
            return None;
        }
        let arguments = self.call_arguments(true);
        let mut outputs = arguments
            .iter()
            .filter(|argument| argument.mode.is_output());
        let result = match (outputs.next(), outputs.next()) {
            (None, _) => format_type(c, &Type::Named(self.return_type.clone()?))?,
            (Some(output), None) => format_type(c, &Type::Named(output.ty.clone()?))?,
            (Some(_), Some(_)) => "record".to_owned(),
        };
        Some(if self.returns_set {
            format!("SETOF {result}")
        } else {
            result
        })
    }

    /// The types of the input arguments, or `None` if any of them is unknown.
    pub(crate) fn input_types(&self) -> Option<Vec<&TypeId>> {
        self.arguments
            .iter()
            .filter(|arg| arg.mode.is_input())
            .map(|arg| arg.ty.as_ref())
            .collect()
    }
}

/// A database operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorInfo {
    pub oid: i64,
    pub schema: String,
    pub name: String,
    pub kind: OperatorKind,
    pub left: Option<TypeId>,
    pub right: Option<TypeId>,
    /// `None` for a shell operator, which has no function yet. Postgres rejects its use.
    pub result: Option<TypeId>,
    /// The volatility of the operator's function. `None` when unknown.
    pub volatility: Option<Behavior>,
}

impl OperatorInfo {
    /// Whether the operator has exactly these argument types. `left` is `None` for a prefix
    /// operator.
    pub(crate) fn has_arguments(&self, left: Option<&TypeId>, right: &TypeId) -> bool {
        self.left.as_ref() == left && self.right.as_ref() == Some(right)
    }

    /// Whether both have the same schema, name and argument types, the `OPERNAMENSP` key that
    /// Postgres looks operators up by. A schema has one operator for each.
    pub(crate) fn is_same_operator(&self, other: &Self) -> bool {
        self.schema == other.schema
            && self.name == other.name
            && self.left == other.left
            && self.right == other.right
    }

    /// A shell operator, made by [`OperatorShellMake`] for a commutator or negator that doesn't
    /// exist.
    ///
    /// [`OperatorShellMake`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_operator.c#L193
    pub(crate) fn shell(schema: String, name: String, left: Option<TypeId>, right: TypeId) -> Self {
        Self {
            // Not an oid of a built-in operator.
            oid: 0,
            schema,
            name,
            kind: if left.is_some() {
                OperatorKind::Infix
            } else {
                OperatorKind::Prefix
            },
            left,
            right: Some(right),
            result: None,
            volatility: None,
        }
    }
}

/// A cast implementation from pg_cast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastMethod {
    Function,
    InputOutput,
    Binary,
}

/// A catalog cast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastInfo {
    pub source: TypeId,
    pub target: TypeId,
    /// The least context the cast applies in.
    pub context: CoercionContext,
    pub method: CastMethod,
}
