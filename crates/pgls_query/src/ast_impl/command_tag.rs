use std::borrow::Cow;

use crate::{
    NodeEnum,
    protobuf::{DiscardMode, ObjectType, VariableSetKind},
};

impl NodeEnum {
    /// Whether the statement, a utility statement, may return rows ([`UtilityReturnsTuples`]):
    /// `EXPLAIN` and `SHOW`, and `CALL`, `FETCH` and `EXECUTE` depending on what they run (a
    /// procedure with output parameters, a cursor, a prepared statement). Not `MOVE`, and no
    /// other utility statement. `None` for the statements that aren't utility statements:
    /// `SELECT`, `INSERT`, `UPDATE`, `DELETE` and `MERGE`.
    ///
    /// [`UtilityReturnsTuples`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2044
    pub fn utility_returns_tuples(&self) -> Option<bool> {
        Some(match self {
            NodeEnum::SelectStmt(_)
            | NodeEnum::InsertStmt(_)
            | NodeEnum::UpdateStmt(_)
            | NodeEnum::DeleteStmt(_)
            | NodeEnum::MergeStmt(_) => return None,
            NodeEnum::FetchStmt(stmt) => !stmt.ismove,
            NodeEnum::CallStmt(_)
            | NodeEnum::ExecuteStmt(_)
            | NodeEnum::ExplainStmt(_)
            | NodeEnum::VariableShowStmt(_) => true,
            _ => false,
        })
    }

    /// The command tag of the statement, a utility statement, which Postgres names it by in its
    /// errors ([`CreateCommandTag`]), like `CREATE TABLE AS` or `ALTER MATERIALIZED VIEW`. `???`
    /// where Postgres has none either. `None` for the statements that aren't utility statements,
    /// see [`Self::utility_returns_tuples`].
    ///
    /// [`CreateCommandTag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2378
    pub fn command_tag(&self) -> Option<Cow<'static, str>> {
        self.utility_returns_tuples()?;
        let object = |prefix: &str, object: ObjectType| match object.command_object() {
            Some(object) => Cow::Owned(format!("{prefix} {object}")),
            None => Cow::Borrowed("???"),
        };
        let tag = match self {
            NodeEnum::TransactionStmt(stmt) => stmt.command_tag().unwrap_or("???"),
            NodeEnum::DeclareCursorStmt(_) => "DECLARE CURSOR",
            NodeEnum::ClosePortalStmt(stmt) if stmt.portalname.is_empty() => "CLOSE CURSOR ALL",
            NodeEnum::ClosePortalStmt(_) => "CLOSE CURSOR",
            NodeEnum::FetchStmt(stmt) if stmt.ismove => "MOVE",
            NodeEnum::FetchStmt(_) => "FETCH",
            NodeEnum::CreateDomainStmt(_) => "CREATE DOMAIN",
            NodeEnum::CreateSchemaStmt(_) => "CREATE SCHEMA",
            NodeEnum::CreateStmt(_) => "CREATE TABLE",
            NodeEnum::CreateTableSpaceStmt(_) => "CREATE TABLESPACE",
            NodeEnum::DropTableSpaceStmt(_) => "DROP TABLESPACE",
            NodeEnum::AlterTableSpaceOptionsStmt(_) => "ALTER TABLESPACE",
            NodeEnum::CreateExtensionStmt(_) => "CREATE EXTENSION",
            NodeEnum::AlterExtensionStmt(_) | NodeEnum::AlterExtensionContentsStmt(_) => {
                "ALTER EXTENSION"
            }
            NodeEnum::CreateFdwStmt(_) => "CREATE FOREIGN DATA WRAPPER",
            NodeEnum::AlterFdwStmt(_) => "ALTER FOREIGN DATA WRAPPER",
            NodeEnum::CreateForeignServerStmt(_) => "CREATE SERVER",
            NodeEnum::AlterForeignServerStmt(_) => "ALTER SERVER",
            NodeEnum::CreateUserMappingStmt(_) => "CREATE USER MAPPING",
            NodeEnum::AlterUserMappingStmt(_) => "ALTER USER MAPPING",
            NodeEnum::DropUserMappingStmt(_) => "DROP USER MAPPING",
            NodeEnum::CreateForeignTableStmt(_) => "CREATE FOREIGN TABLE",
            NodeEnum::ImportForeignSchemaStmt(_) => "IMPORT FOREIGN SCHEMA",
            NodeEnum::DropStmt(stmt) => return Some(object("DROP", stmt.remove_type())),
            NodeEnum::TruncateStmt(_) => "TRUNCATE TABLE",
            NodeEnum::CommentStmt(_) => "COMMENT",
            NodeEnum::SecLabelStmt(_) => "SECURITY LABEL",
            NodeEnum::CopyStmt(_) => "COPY",
            NodeEnum::RenameStmt(stmt) => {
                let renamed = match stmt.rename_type() {
                    ObjectType::ObjectColumn => stmt.relation_type(),
                    renamed => renamed,
                };
                return Some(object("ALTER", renamed));
            }
            NodeEnum::AlterObjectDependsStmt(stmt) => {
                return Some(object("ALTER", stmt.object_type()));
            }
            NodeEnum::AlterObjectSchemaStmt(stmt) => {
                return Some(object("ALTER", stmt.object_type()));
            }
            NodeEnum::AlterOwnerStmt(stmt) => return Some(object("ALTER", stmt.object_type())),
            NodeEnum::AlterTableMoveAllStmt(stmt) => return Some(object("ALTER", stmt.objtype())),
            NodeEnum::AlterTableStmt(stmt) => return Some(object("ALTER", stmt.objtype())),
            NodeEnum::AlterDomainStmt(_) => "ALTER DOMAIN",
            NodeEnum::AlterFunctionStmt(stmt) => return Some(object("ALTER", stmt.objtype())),
            NodeEnum::GrantStmt(stmt) if stmt.is_grant => "GRANT",
            NodeEnum::GrantStmt(_) => "REVOKE",
            NodeEnum::GrantRoleStmt(stmt) if stmt.is_grant => "GRANT ROLE",
            NodeEnum::GrantRoleStmt(_) => "REVOKE ROLE",
            NodeEnum::AlterDefaultPrivilegesStmt(_) => "ALTER DEFAULT PRIVILEGES",
            NodeEnum::DefineStmt(stmt) => return Some(object("CREATE", stmt.kind())),
            NodeEnum::CompositeTypeStmt(_)
            | NodeEnum::CreateEnumStmt(_)
            | NodeEnum::CreateRangeStmt(_) => "CREATE TYPE",
            NodeEnum::AlterEnumStmt(_) => "ALTER TYPE",
            NodeEnum::ViewStmt(_) => "CREATE VIEW",
            NodeEnum::CreateFunctionStmt(stmt) if stmt.is_procedure => "CREATE PROCEDURE",
            NodeEnum::CreateFunctionStmt(_) => "CREATE FUNCTION",
            NodeEnum::IndexStmt(_) => "CREATE INDEX",
            NodeEnum::RuleStmt(_) => "CREATE RULE",
            NodeEnum::CreateSeqStmt(_) => "CREATE SEQUENCE",
            NodeEnum::AlterSeqStmt(_) => "ALTER SEQUENCE",
            NodeEnum::DoStmt(_) => "DO",
            NodeEnum::CreatedbStmt(_) => "CREATE DATABASE",
            NodeEnum::AlterDatabaseStmt(_)
            | NodeEnum::AlterDatabaseRefreshCollStmt(_)
            | NodeEnum::AlterDatabaseSetStmt(_) => "ALTER DATABASE",
            NodeEnum::DropdbStmt(_) => "DROP DATABASE",
            NodeEnum::NotifyStmt(_) => "NOTIFY",
            NodeEnum::ListenStmt(_) => "LISTEN",
            NodeEnum::UnlistenStmt(_) => "UNLISTEN",
            NodeEnum::LoadStmt(_) => "LOAD",
            NodeEnum::CallStmt(_) => "CALL",
            NodeEnum::ClusterStmt(_) => "CLUSTER",
            NodeEnum::VacuumStmt(stmt) if stmt.is_vacuumcmd => "VACUUM",
            NodeEnum::VacuumStmt(_) => "ANALYZE",
            NodeEnum::ExplainStmt(_) => "EXPLAIN",
            NodeEnum::CreateTableAsStmt(stmt) => match stmt.objtype() {
                ObjectType::ObjectTable if stmt.is_select_into => "SELECT INTO",
                ObjectType::ObjectTable => "CREATE TABLE AS",
                ObjectType::ObjectMatview => "CREATE MATERIALIZED VIEW",
                _ => "???",
            },
            NodeEnum::RefreshMatViewStmt(_) => "REFRESH MATERIALIZED VIEW",
            NodeEnum::AlterSystemStmt(_) => "ALTER SYSTEM",
            NodeEnum::VariableSetStmt(stmt) => match stmt.kind() {
                VariableSetKind::VarSetValue
                | VariableSetKind::VarSetCurrent
                | VariableSetKind::VarSetDefault
                | VariableSetKind::VarSetMulti => "SET",
                VariableSetKind::VarReset | VariableSetKind::VarResetAll => "RESET",
                VariableSetKind::Undefined => "???",
            },
            NodeEnum::VariableShowStmt(_) => "SHOW",
            NodeEnum::DiscardStmt(stmt) => match stmt.target() {
                DiscardMode::DiscardAll => "DISCARD ALL",
                DiscardMode::DiscardPlans => "DISCARD PLANS",
                DiscardMode::DiscardTemp => "DISCARD TEMP",
                DiscardMode::DiscardSequences => "DISCARD SEQUENCES",
                DiscardMode::Undefined => "???",
            },
            NodeEnum::CreateTransformStmt(_) => "CREATE TRANSFORM",
            NodeEnum::CreateTrigStmt(_) => "CREATE TRIGGER",
            NodeEnum::CreateEventTrigStmt(_) => "CREATE EVENT TRIGGER",
            NodeEnum::AlterEventTrigStmt(_) => "ALTER EVENT TRIGGER",
            NodeEnum::CreatePlangStmt(_) => "CREATE LANGUAGE",
            NodeEnum::CreateRoleStmt(_) => "CREATE ROLE",
            NodeEnum::AlterRoleStmt(_) | NodeEnum::AlterRoleSetStmt(_) => "ALTER ROLE",
            NodeEnum::DropRoleStmt(_) => "DROP ROLE",
            NodeEnum::DropOwnedStmt(_) => "DROP OWNED",
            NodeEnum::ReassignOwnedStmt(_) => "REASSIGN OWNED",
            NodeEnum::LockStmt(_) => "LOCK TABLE",
            NodeEnum::ConstraintsSetStmt(_) => "SET CONSTRAINTS",
            NodeEnum::CheckPointStmt(_) => "CHECKPOINT",
            NodeEnum::ReindexStmt(_) => "REINDEX",
            NodeEnum::CreateConversionStmt(_) => "CREATE CONVERSION",
            NodeEnum::CreateCastStmt(_) => "CREATE CAST",
            NodeEnum::CreateOpClassStmt(_) => "CREATE OPERATOR CLASS",
            NodeEnum::CreateOpFamilyStmt(_) => "CREATE OPERATOR FAMILY",
            NodeEnum::AlterOpFamilyStmt(_) => "ALTER OPERATOR FAMILY",
            NodeEnum::AlterOperatorStmt(_) => "ALTER OPERATOR",
            NodeEnum::AlterTypeStmt(_) => "ALTER TYPE",
            NodeEnum::AlterTsdictionaryStmt(_) => "ALTER TEXT SEARCH DICTIONARY",
            NodeEnum::AlterTsconfigurationStmt(_) => "ALTER TEXT SEARCH CONFIGURATION",
            NodeEnum::CreatePolicyStmt(_) => "CREATE POLICY",
            NodeEnum::AlterPolicyStmt(_) => "ALTER POLICY",
            NodeEnum::CreateAmStmt(_) => "CREATE ACCESS METHOD",
            NodeEnum::CreatePublicationStmt(_) => "CREATE PUBLICATION",
            NodeEnum::AlterPublicationStmt(_) => "ALTER PUBLICATION",
            NodeEnum::CreateSubscriptionStmt(_) => "CREATE SUBSCRIPTION",
            NodeEnum::AlterSubscriptionStmt(_) => "ALTER SUBSCRIPTION",
            NodeEnum::DropSubscriptionStmt(_) => "DROP SUBSCRIPTION",
            NodeEnum::AlterCollationStmt(_) => "ALTER COLLATION",
            NodeEnum::PrepareStmt(_) => "PREPARE",
            NodeEnum::ExecuteStmt(_) => "EXECUTE",
            NodeEnum::CreateStatsStmt(_) => "CREATE STATISTICS",
            NodeEnum::AlterStatsStmt(_) => "ALTER STATISTICS",
            NodeEnum::DeallocateStmt(stmt) if stmt.name.is_empty() => "DEALLOCATE ALL",
            NodeEnum::DeallocateStmt(_) => "DEALLOCATE",
            _ => "???",
        };
        Some(Cow::Borrowed(tag))
    }
}

impl ObjectType {
    /// The object that the command tag of a `DROP`, `ALTER` or `CREATE` of an object of this
    /// type names, like `MATERIALIZED VIEW`: for a column or a constraint, its table or domain
    /// ([`AlterObjectTypeCommandTag`] and the cases of `DropStmt` and `DefineStmt` in
    /// [`CreateCommandTag`]). `None` for the types that have none.
    ///
    /// [`AlterObjectTypeCommandTag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2232
    /// [`CreateCommandTag`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2378
    fn command_object(self) -> Option<&'static str> {
        Some(match self {
            ObjectType::ObjectAccessMethod => "ACCESS METHOD",
            ObjectType::ObjectAggregate => "AGGREGATE",
            ObjectType::ObjectAttribute | ObjectType::ObjectType => "TYPE",
            ObjectType::ObjectCast => "CAST",
            ObjectType::ObjectCollation => "COLLATION",
            ObjectType::ObjectColumn
            | ObjectType::ObjectTable
            | ObjectType::ObjectTabconstraint => "TABLE",
            ObjectType::ObjectConversion => "CONVERSION",
            ObjectType::ObjectDatabase => "DATABASE",
            ObjectType::ObjectDomain | ObjectType::ObjectDomconstraint => "DOMAIN",
            ObjectType::ObjectEventTrigger => "EVENT TRIGGER",
            ObjectType::ObjectExtension => "EXTENSION",
            ObjectType::ObjectFdw => "FOREIGN DATA WRAPPER",
            ObjectType::ObjectForeignServer => "SERVER",
            ObjectType::ObjectForeignTable => "FOREIGN TABLE",
            ObjectType::ObjectFunction => "FUNCTION",
            ObjectType::ObjectIndex => "INDEX",
            ObjectType::ObjectLanguage => "LANGUAGE",
            ObjectType::ObjectLargeobject => "LARGE OBJECT",
            ObjectType::ObjectMatview => "MATERIALIZED VIEW",
            ObjectType::ObjectOpclass => "OPERATOR CLASS",
            ObjectType::ObjectOperator => "OPERATOR",
            ObjectType::ObjectOpfamily => "OPERATOR FAMILY",
            ObjectType::ObjectPolicy => "POLICY",
            ObjectType::ObjectProcedure => "PROCEDURE",
            ObjectType::ObjectPublication => "PUBLICATION",
            ObjectType::ObjectRole => "ROLE",
            ObjectType::ObjectRoutine => "ROUTINE",
            ObjectType::ObjectRule => "RULE",
            ObjectType::ObjectSchema => "SCHEMA",
            ObjectType::ObjectSequence => "SEQUENCE",
            ObjectType::ObjectStatisticExt => "STATISTICS",
            ObjectType::ObjectSubscription => "SUBSCRIPTION",
            ObjectType::ObjectTablespace => "TABLESPACE",
            ObjectType::ObjectTransform => "TRANSFORM",
            ObjectType::ObjectTrigger => "TRIGGER",
            ObjectType::ObjectTsconfiguration => "TEXT SEARCH CONFIGURATION",
            ObjectType::ObjectTsdictionary => "TEXT SEARCH DICTIONARY",
            ObjectType::ObjectTsparser => "TEXT SEARCH PARSER",
            ObjectType::ObjectTstemplate => "TEXT SEARCH TEMPLATE",
            ObjectType::ObjectView => "VIEW",
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    fn tag(sql: &str) -> Option<String> {
        let root = crate::parse(sql).unwrap().into_root().unwrap();
        root.command_tag().map(|tag| tag.into_owned())
    }

    #[test]
    fn command_tags() {
        let tags: Vec<_> = [
            "select 1",
            "end",
            "move next from c",
            "create table t as select 1",
            "select 1 into t",
            "create materialized view v as select 1",
            "drop materialized view v",
            "drop text search parser p",
            "alter table t rename column a to b",
            "alter materialized view v rename column a to b",
            "alter table t rename constraint c to d",
            "alter type t rename attribute a to b",
            "alter server s owner to r",
            "alter index i set tablespace s",
            "alter procedure p() set schema s",
            "create aggregate a (sfunc = f, stype = int)",
            "analyze",
            "reset all",
            "deallocate all",
            "close all",
        ]
        .into_iter()
        .map(tag)
        .collect();
        assert_eq!(
            tags,
            [
                None,
                Some("COMMIT"),
                Some("MOVE"),
                Some("CREATE TABLE AS"),
                // `SELECT INTO` is a `SELECT` in the parse tree.
                None,
                Some("CREATE MATERIALIZED VIEW"),
                Some("DROP MATERIALIZED VIEW"),
                Some("DROP TEXT SEARCH PARSER"),
                Some("ALTER TABLE"),
                Some("ALTER MATERIALIZED VIEW"),
                Some("ALTER TABLE"),
                Some("ALTER TYPE"),
                Some("ALTER SERVER"),
                Some("ALTER INDEX"),
                Some("ALTER PROCEDURE"),
                Some("CREATE AGGREGATE"),
                Some("ANALYZE"),
                Some("RESET"),
                Some("DEALLOCATE ALL"),
                Some("CLOSE CURSOR ALL"),
            ]
            .map(|tag| tag.map(str::to_string))
        );
    }

    #[test]
    fn utility_statements_that_return_tuples() {
        let returns = |sql: &str| {
            crate::parse(sql)
                .unwrap()
                .into_root()
                .unwrap()
                .utility_returns_tuples()
        };
        assert_eq!(returns("insert into t values (1)"), None);
        assert_eq!(returns("explain select 1"), Some(true));
        assert_eq!(returns("show search_path"), Some(true));
        assert_eq!(returns("fetch next from c"), Some(true));
        assert_eq!(returns("execute q"), Some(true));
        assert_eq!(returns("call p()"), Some(true));
        assert_eq!(returns("move next from c"), Some(false));
        assert_eq!(returns("vacuum"), Some(false));
        assert_eq!(returns("create table t (id int)"), Some(false));
    }
}
