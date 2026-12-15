use crate::protobuf::ObjectType;

impl ObjectType {
    /// Whether a statement that names a routine as this kind, `FUNCTION`, `PROCEDURE` or
    /// `ROUTINE`, finds a procedure if `is_procedure`, else a function. Postgres rejects a
    /// procedure as a `FUNCTION` and a function as a `PROCEDURE`, "... is not a function"
    /// ([`LookupFuncWithArgs`]), and skips it for a name without arguments.
    ///
    /// [`LookupFuncWithArgs`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L2404
    pub fn finds_routine(self, is_procedure: bool) -> bool {
        match self {
            ObjectType::ObjectFunction => !is_procedure,
            ObjectType::ObjectProcedure => is_procedure,
            ObjectType::ObjectRoutine => true,
            _ => false,
        }
    }

    /// Whether objects of the type are relations: tables, views, materialized views, foreign
    /// tables and sequences.
    pub fn is_relation(self) -> bool {
        matches!(
            self,
            ObjectType::ObjectTable
                | ObjectType::ObjectView
                | ObjectType::ObjectMatview
                | ObjectType::ObjectForeignTable
                | ObjectType::ObjectSequence
        )
    }

    /// The object type as a noun with its article, e.g. "a view", for diagnostic messages.
    pub fn noun(self) -> &'static str {
        match self {
            ObjectType::ObjectAccessMethod => "an access method",
            ObjectType::ObjectAggregate => "an aggregate",
            ObjectType::ObjectAttribute => "an attribute",
            ObjectType::ObjectCast => "a cast",
            ObjectType::ObjectCollation => "a collation",
            ObjectType::ObjectColumn => "a column",
            ObjectType::ObjectConversion => "a conversion",
            ObjectType::ObjectDatabase => "a database",
            ObjectType::ObjectDomain => "a domain",
            ObjectType::ObjectDomconstraint | ObjectType::ObjectTabconstraint => "a constraint",
            ObjectType::ObjectEventTrigger => "an event trigger",
            ObjectType::ObjectExtension => "an extension",
            ObjectType::ObjectFdw => "a foreign-data wrapper",
            ObjectType::ObjectForeignServer => "a foreign server",
            ObjectType::ObjectForeignTable => "a foreign table",
            ObjectType::ObjectFunction => "a function",
            ObjectType::ObjectIndex => "an index",
            ObjectType::ObjectLanguage => "a language",
            ObjectType::ObjectMatview => "a materialized view",
            ObjectType::ObjectOpclass => "an operator class",
            ObjectType::ObjectOperator => "an operator",
            ObjectType::ObjectOpfamily => "an operator family",
            ObjectType::ObjectPolicy => "a policy",
            ObjectType::ObjectProcedure => "a procedure",
            ObjectType::ObjectPublication => "a publication",
            ObjectType::ObjectRole => "a role",
            ObjectType::ObjectRoutine => "a routine",
            ObjectType::ObjectRule => "a rule",
            ObjectType::ObjectSchema => "a schema",
            ObjectType::ObjectSequence => "a sequence",
            ObjectType::ObjectStatisticExt => "a statistics object",
            ObjectType::ObjectSubscription => "a subscription",
            ObjectType::ObjectTable => "a table",
            ObjectType::ObjectTablespace => "a tablespace",
            ObjectType::ObjectTransform => "a transform",
            ObjectType::ObjectTrigger => "a trigger",
            ObjectType::ObjectTsconfiguration => "a text search configuration",
            ObjectType::ObjectTsdictionary => "a text search dictionary",
            ObjectType::ObjectTsparser => "a text search parser",
            ObjectType::ObjectTstemplate => "a text search template",
            ObjectType::ObjectType => "a type",
            ObjectType::ObjectUserMapping => "a user mapping",
            ObjectType::ObjectView => "a view",
            _ => "an object",
        }
    }
}
