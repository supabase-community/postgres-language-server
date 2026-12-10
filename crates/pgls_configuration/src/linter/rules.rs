//! Generated file, do not edit by hand, see `xtask/codegen`

#![doc = r" Generated file, do not edit by hand, see `xtask/codegen`"]
use crate::rules::{RuleConfiguration, RulePlainConfiguration};
use pgls_analyser::RuleOptions;
use pgls_configuration_macros::Merge;
use pgls_diagnostics::Severity;
#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[doc = r" The static metadata of a linter rule."]
#[derive(Clone, Copy, Debug)]
pub struct LinterRuleMetadata {
    pub group: &'static str,
    pub name: &'static str,
    pub recommended: bool,
    pub severity: Severity,
}
#[doc = r" All linter rules, sorted by name."]
pub const LINTER_RULES: &[LinterRuleMetadata] = &[
    LinterRuleMetadata {
        group: "safety",
        name: "addSerialColumn",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "addingFieldWithDefault",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "addingForeignKeyConstraint",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "addingNotNullField",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "addingPrimaryKeyConstraint",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "addingRequiredField",
        recommended: false,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "ambiguousColumn",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "assignmentTypeMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "avoidAddingExclusionConstraint",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "avoidAlterEnumAddValue",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "avoidAttachingPartition",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "avoidCreateTrigger",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "avoidEnableDisableTrigger",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "avoidWideLockWindow",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterDatabaseOptions",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "banAlterDomainWithAddConstraint",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterExtension",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterFunctionOptions",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterGeneratedExpression",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterIdentity",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterPolicyCondition",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterPolicyRoles",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterRoleOptions",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterRowLevelSecurity",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterSystemOptions",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banAlterViewOptions",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "banCharField",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "banConcurrentIndexCreationInTransaction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "banCreateDomainWithConstraint",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDeleteWithoutWhere",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropColumn",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropConstraint",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropDatabase",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropDefault",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropDomain",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropExtension",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropFunction",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropGeneratedExpression",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropNotNull",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropPolicy",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropSchema",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropSequence",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropTable",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "banDropTrigger",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropType",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banDropView",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "banDuplicateColumnAssignments",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "banNonTransactionalStatementInTransaction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banReplaceViewFunction",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banReplicaIdentity",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banSetSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banTruncate",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banTruncateCascade",
        recommended: false,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "banUncommittedTransaction",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "banUpdateWithoutWhere",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "banVacuumFull",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "changingColumnType",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "constraintMissingNotValid",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "creatingEnum",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "disallowUniqueConstraint",
        recommended: false,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "functionArgumentMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "functionReturnTypeMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "generatedColumnAssignment",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "identifierTooLong",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "insertColumnMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "intoTargetMismatch",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "invalidCallArgument",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "invalidCast",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "invalidDropTypeSignature",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "invalidFormatString",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "invalidMerge",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "invalidSelectInto",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "invalidSequenceReference",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "lockTimeoutWarning",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "missingFromClauseEntry",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "multipleAlterTable",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noAutomaticVariableAssignment",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "performance",
        name: "noCompositeOutParameter",
        recommended: false,
        severity: Severity::Information,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "noConstantAssignment",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "performance",
        name: "noConstantExecute",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noCopyClientInFunction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "performance",
        name: "noImplicitAssignmentCast",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noIntoWithoutReturning",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noLabeledExpression",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noMultiColumnExpression",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noQueryInExpression",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "noRefcursorName",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noReraiseOutsideHandler",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "style",
        name: "noReservedKeywordNames",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "noShadowedParameters",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "noShadowedVariables",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noStackedDiagnosticsOutsideHandler",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noTransactionControlInFunction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnassignedOutParameters",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnassignedRecord",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUndefinedExecuteParameters",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnreachableCode",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnreadParameters",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnreadVariables",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "security",
        name: "noUnsafeDynamicSql",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnusedExecuteParameters",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnusedFormatArguments",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnusedParameters",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noUnusedVariables",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "noWriteInStableFunction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "operatorTypeMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "plpgsqlReturnTypeMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "plpgsqlTypeMismatch",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "performance",
        name: "preferAssignment",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "preferBigInt",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "preferIdentity",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "preferJsonb",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "performance",
        name: "preferLowerVolatility",
        recommended: false,
        severity: Severity::Information,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "preferRobustStmts",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "preferTextField",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "preferTimestamptz",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "renamingColumn",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "renamingObject",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "destructive",
        name: "renamingTable",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireColumnQualifier",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireConcurrentDetachPartition",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireConcurrentIndexCreation",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireConcurrentIndexDeletion",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireConcurrentRefreshMatview",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireConcurrentReindex",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireEnumValueOrdering",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireFunctionSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "security",
        name: "requireFunctionSearchPath",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireIdleInTransactionTimeout",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireOperatorSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireRelationSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "requireReturn",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "requireSelectInto",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireSeparateConstraintValidation",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "requireStatementTimeout",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireTableSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "style",
        name: "requireTypeSchema",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "safety",
        name: "runningStatementWhileHoldingAccessExclusive",
        recommended: true,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "correctness",
        name: "transactionNesting",
        recommended: false,
        severity: Severity::Warning,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "unknownColumn",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "unknownFunction",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "unknownRelation",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "unknownSchema",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "unknownType",
        recommended: true,
        severity: Severity::Error,
    },
    LinterRuleMetadata {
        group: "typecheck",
        name: "volatilityMismatch",
        recommended: false,
        severity: Severity::Warning,
    },
];
#[doc = r" All linter groups."]
pub const LINTER_GROUPS: &[&str] = &[
    "correctness",
    "safety",
    "security",
    "destructive",
    "performance",
    "style",
    "typecheck",
    "nursery",
];
#[derive(Clone, Debug, Default, Deserialize, Eq, Merge, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "LinterRules"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rules {
    #[doc = r" It enables the lint rules recommended by Postgres Language Server. `true` by default."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<bool>,
    #[doc = r" It enables ALL rules. The rules that belong to `nursery` won't be enabled."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[doc = "Adding a column with a SERIAL type or GENERATED ALWAYS AS ... STORED causes a full table rewrite."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_serial_column: Option<RuleConfiguration<pgls_analyser::options::AddSerialColumn>>,
    #[doc = "Adding a column with a DEFAULT value may lead to a table rewrite while holding an ACCESS EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_field_with_default:
        Option<RuleConfiguration<pgls_analyser::options::AddingFieldWithDefault>>,
    #[doc = "Adding a foreign key constraint requires a table scan and a SHARE ROW EXCLUSIVE lock on both tables, which blocks writes."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_foreign_key_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AddingForeignKeyConstraint>>,
    #[doc = "Setting a column NOT NULL blocks reads while the table is scanned."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_not_null_field:
        Option<RuleConfiguration<pgls_analyser::options::AddingNotNullField>>,
    #[doc = "Adding a primary key constraint results in locks and table rewrites."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_primary_key_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AddingPrimaryKeyConstraint>>,
    #[doc = "Adding a new column that is NOT NULL and has no default value to an existing table effectively makes it required."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_required_field:
        Option<RuleConfiguration<pgls_analyser::options::AddingRequiredField>>,
    #[doc = "An unqualified column name matches columns of more than one relation in scope."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ambiguous_column: Option<RuleConfiguration<pgls_analyser::options::AmbiguousColumn>>,
    #[doc = "An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignment_type_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::AssignmentTypeMismatch>>,
    #[doc = "Adding an exclusion constraint acquires an ACCESS EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_adding_exclusion_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAddingExclusionConstraint>>,
    #[doc = "ALTER TYPE ... ADD VALUE cannot run inside a transaction block in older Postgres versions."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_alter_enum_add_value:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAlterEnumAddValue>>,
    #[doc = "Attaching a partition acquires an ACCESS EXCLUSIVE lock on the partition."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_attaching_partition:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAttachingPartition>>,
    #[doc = "Creating a trigger acquires a SHARE ROW EXCLUSIVE lock on the table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_create_trigger: Option<RuleConfiguration<pgls_analyser::options::AvoidCreateTrigger>>,
    #[doc = "Enabling or disabling a trigger acquires a SHARE ROW EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_enable_disable_trigger:
        Option<RuleConfiguration<pgls_analyser::options::AvoidEnableDisableTrigger>>,
    #[doc = "Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_wide_lock_window:
        Option<RuleConfiguration<pgls_analyser::options::AvoidWideLockWindow>>,
    #[doc = "Changing the options or settings of a database may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_database_options:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterDatabaseOptions>>,
    #[doc = "Adding a constraint to a domain has poor support for online migrations."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_domain_with_add_constraint:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterDomainWithAddConstraint>>,
    #[doc = "Updating an extension or removing an object from it may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_extension: Option<RuleConfiguration<pgls_analyser::options::BanAlterExtension>>,
    #[doc = "Changing the options of a function, procedure or routine may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_function_options:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterFunctionOptions>>,
    #[doc = "Adding a generated column or changing its expression may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_generated_expression:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterGeneratedExpression>>,
    #[doc = "Changing the identity of a column may break inserts from existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_identity: Option<RuleConfiguration<pgls_analyser::options::BanAlterIdentity>>,
    #[doc = "Changing the condition of a policy may change access for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_policy_condition:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterPolicyCondition>>,
    #[doc = "Changing the roles of a policy may change access for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_policy_roles:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterPolicyRoles>>,
    #[doc = "Changing the options or settings of a role may change access or behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_role_options:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterRoleOptions>>,
    #[doc = "Changing row level security on a table may change access for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_row_level_security:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterRowLevelSecurity>>,
    #[doc = "Changing the server configuration may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_system_options:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterSystemOptions>>,
    #[doc = "Changing the options of a view may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_alter_view_options:
        Option<RuleConfiguration<pgls_analyser::options::BanAlterViewOptions>>,
    #[doc = "Using CHAR(n) or CHARACTER(n) types is discouraged."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_char_field: Option<RuleConfiguration<pgls_analyser::options::BanCharField>>,
    #[doc = "Concurrent index operations are not allowed within a transaction."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_concurrent_index_creation_in_transaction:
        Option<RuleConfiguration<pgls_analyser::options::BanConcurrentIndexCreationInTransaction>>,
    #[doc = "Domains with constraints have poor support for online migrations."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_create_domain_with_constraint:
        Option<RuleConfiguration<pgls_analyser::options::BanCreateDomainWithConstraint>>,
    #[doc = "A DELETE statement without a WHERE clause will remove all rows from the table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_delete_without_where:
        Option<RuleConfiguration<pgls_analyser::options::BanDeleteWithoutWhere>>,
    #[doc = "Dropping a column may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_column: Option<RuleConfiguration<pgls_analyser::options::BanDropColumn>>,
    #[doc = "Dropping a constraint may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_constraint: Option<RuleConfiguration<pgls_analyser::options::BanDropConstraint>>,
    #[doc = "Dropping a database may break existing clients (and everything else, really)."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_database: Option<RuleConfiguration<pgls_analyser::options::BanDropDatabase>>,
    #[doc = "Dropping a column or domain default may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_default: Option<RuleConfiguration<pgls_analyser::options::BanDropDefault>>,
    #[doc = "Dropping a domain may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_domain: Option<RuleConfiguration<pgls_analyser::options::BanDropDomain>>,
    #[doc = "Dropping an extension may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_extension: Option<RuleConfiguration<pgls_analyser::options::BanDropExtension>>,
    #[doc = "Dropping a function, procedure, routine, or aggregate may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_function: Option<RuleConfiguration<pgls_analyser::options::BanDropFunction>>,
    #[doc = "Dropping the expression of a generated column may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_generated_expression:
        Option<RuleConfiguration<pgls_analyser::options::BanDropGeneratedExpression>>,
    #[doc = "Dropping a NOT NULL constraint may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_not_null: Option<RuleConfiguration<pgls_analyser::options::BanDropNotNull>>,
    #[doc = "Dropping a policy or rule may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_policy: Option<RuleConfiguration<pgls_analyser::options::BanDropPolicy>>,
    #[doc = "Dropping a schema will remove all objects within it and may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_schema: Option<RuleConfiguration<pgls_analyser::options::BanDropSchema>>,
    #[doc = "Dropping a sequence may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_sequence: Option<RuleConfiguration<pgls_analyser::options::BanDropSequence>>,
    #[doc = "Dropping a table may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_table: Option<RuleConfiguration<pgls_analyser::options::BanDropTable>>,
    #[doc = "Dropping a trigger acquires an ACCESS EXCLUSIVE lock on the table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_trigger: Option<RuleConfiguration<pgls_analyser::options::BanDropTrigger>>,
    #[doc = "Dropping a type, cast, operator, operator class, or operator family may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_type: Option<RuleConfiguration<pgls_analyser::options::BanDropType>>,
    #[doc = "Dropping a view or materialized view may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_view: Option<RuleConfiguration<pgls_analyser::options::BanDropView>>,
    #[doc = "A column is assigned or declared more than once."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_duplicate_column_assignments:
        Option<RuleConfiguration<pgls_analyser::options::BanDuplicateColumnAssignments>>,
    #[doc = "Statements that Postgres can't run inside a transaction block."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_non_transactional_statement_in_transaction: Option<
        RuleConfiguration<pgls_analyser::options::BanNonTransactionalStatementInTransaction>,
    >,
    #[doc = "Replacing a view, function, procedure, trigger, rule or aggregate may change behaviour for existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_replace_view_function:
        Option<RuleConfiguration<pgls_analyser::options::BanReplaceViewFunction>>,
    #[doc = "Changing the replica identity of a table or a publication may break logical replication consumers."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_replica_identity: Option<RuleConfiguration<pgls_analyser::options::BanReplicaIdentity>>,
    #[doc = "Moving an object to another schema may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_set_schema: Option<RuleConfiguration<pgls_analyser::options::BanSetSchema>>,
    #[doc = "Truncating a table removes all rows and can cause data loss in production."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_truncate: Option<RuleConfiguration<pgls_analyser::options::BanTruncate>>,
    #[doc = "Using TRUNCATE's CASCADE option will truncate any tables that are also foreign-keyed to the specified tables."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_truncate_cascade: Option<RuleConfiguration<pgls_analyser::options::BanTruncateCascade>>,
    #[doc = "A transaction is started but never committed or rolled back."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_uncommitted_transaction:
        Option<RuleConfiguration<pgls_analyser::options::BanUncommittedTransaction>>,
    #[doc = "An UPDATE statement without a WHERE clause will modify all rows in the table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_update_without_where:
        Option<RuleConfiguration<pgls_analyser::options::BanUpdateWithoutWhere>>,
    #[doc = "VACUUM FULL rewrites the entire table and acquires an ACCESS EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_vacuum_full: Option<RuleConfiguration<pgls_analyser::options::BanVacuumFull>>,
    #[doc = "Changing a column type may require a table rewrite and break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changing_column_type: Option<RuleConfiguration<pgls_analyser::options::ChangingColumnType>>,
    #[doc = "Adding constraints without NOT VALID blocks all reads and writes."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint_missing_not_valid:
        Option<RuleConfiguration<pgls_analyser::options::ConstraintMissingNotValid>>,
    #[doc = "Creating enum types is not recommended for new applications."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creating_enum: Option<RuleConfiguration<pgls_analyser::options::CreatingEnum>>,
    #[doc = "Disallow adding a UNIQUE constraint without using an existing index."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disallow_unique_constraint:
        Option<RuleConfiguration<pgls_analyser::options::DisallowUniqueConstraint>>,
    #[doc = "A function name and argument count exist, but its argument types do not select exactly one overload, or CALL selects a function that isn't a procedure."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function_argument_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::FunctionArgumentMismatch>>,
    #[doc = "The final statement of a SQL function doesn't return what the function is declared to return."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function_return_type_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::FunctionReturnTypeMismatch>>,
    #[doc = "An INSERT or UPDATE assigns a value to a generated column or a GENERATED ALWAYS identity column."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated_column_assignment:
        Option<RuleConfiguration<pgls_analyser::options::GeneratedColumnAssignment>>,
    #[doc = "Identifiers longer than 63 bytes are silently truncated."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier_too_long: Option<RuleConfiguration<pgls_analyser::options::IdentifierTooLong>>,
    #[doc = "An INSERT has a different number of target columns than values."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert_column_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::InsertColumnMismatch>>,
    #[doc = "A query of a PL/pgSQL function or DO block returns more or fewer columns than the variables it is assigned to."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub into_target_mismatch: Option<RuleConfiguration<pgls_analyser::options::IntoTargetMismatch>>,
    #[doc = "A CALL in a PL/pgSQL function or DO block passes something other than a variable to an output parameter of the procedure."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_call_argument:
        Option<RuleConfiguration<pgls_analyser::options::InvalidCallArgument>>,
    #[doc = "An explicit cast is not permitted between the source and target types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_cast: Option<RuleConfiguration<pgls_analyser::options::InvalidCast>>,
    #[doc = "DROP TYPE and DROP DOMAIN don't take a parameter list."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_drop_type_signature:
        Option<RuleConfiguration<pgls_analyser::options::InvalidDropTypeSignature>>,
    #[doc = "A format() call whose format string Postgres rejects."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_format_string:
        Option<RuleConfiguration<pgls_analyser::options::InvalidFormatString>>,
    #[doc = "A MERGE, or merge_action(), that Postgres rejects."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_merge: Option<RuleConfiguration<pgls_analyser::options::InvalidMerge>>,
    #[doc = "A SELECT ... INTO that Postgres rejects."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_select_into: Option<RuleConfiguration<pgls_analyser::options::InvalidSelectInto>>,
    #[doc = "nextval, currval or setval of a relation that isn't a sequence."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_sequence_reference:
        Option<RuleConfiguration<pgls_analyser::options::InvalidSequenceReference>>,
    #[doc = "Taking a dangerous lock without setting a lock timeout can cause indefinite blocking."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_timeout_warning: Option<RuleConfiguration<pgls_analyser::options::LockTimeoutWarning>>,
    #[doc = "A column is qualified with a name that is not in the FROM clause."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_from_clause_entry:
        Option<RuleConfiguration<pgls_analyser::options::MissingFromClauseEntry>>,
    #[doc = "Multiple ALTER TABLE statements on the same table should be combined into a single statement."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiple_alter_table: Option<RuleConfiguration<pgls_analyser::options::MultipleAlterTable>>,
    #[doc = "Assignments to the variables that PL/pgSQL sets itself: the variable of an integer FOR loop, FOUND and the TG_ variables."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_automatic_variable_assignment:
        Option<RuleConfiguration<pgls_analyser::options::NoAutomaticVariableAssignment>>,
    #[doc = "Composite OUT parameters of a PL/pgSQL function or procedure with other OUT parameters."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_composite_out_parameter:
        Option<RuleConfiguration<pgls_analyser::options::NoCompositeOutParameter>>,
    #[doc = "A CONSTANT variable passed to an output parameter of a procedure, or opened as a cursor without a name."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_constant_assignment:
        Option<RuleConfiguration<pgls_analyser::options::NoConstantAssignment>>,
    #[doc = "A PL/pgSQL EXECUTE of a string constant without parameters, which can be a plain SQL statement."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_constant_execute: Option<RuleConfiguration<pgls_analyser::options::NoConstantExecute>>,
    #[doc = "COPY FROM STDIN or COPY TO STDOUT in PL/pgSQL."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_copy_client_in_function:
        Option<RuleConfiguration<pgls_analyser::options::NoCopyClientInFunction>>,
    #[doc = "A value of a PL/pgSQL function or DO block that is converted to the type of the variable it is assigned to each time it runs."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_implicit_assignment_cast:
        Option<RuleConfiguration<pgls_analyser::options::NoImplicitAssignmentCast>>,
    #[doc = "INTO on an INSERT, UPDATE, DELETE or MERGE without RETURNING, or RETURN QUERY or a cursor over a statement that returns no rows."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_into_without_returning:
        Option<RuleConfiguration<pgls_analyser::options::NoIntoWithoutReturning>>,
    #[doc = "An expression of a PL/pgSQL function or DO block that ends in a word Postgres reads as a label."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_labeled_expression:
        Option<RuleConfiguration<pgls_analyser::options::NoLabeledExpression>>,
    #[doc = "An expression of a PL/pgSQL function or DO block that returns several columns, like x := 1, 2."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_multi_column_expression:
        Option<RuleConfiguration<pgls_analyser::options::NoMultiColumnExpression>>,
    #[doc = "An expression of a PL/pgSQL function or DO block that is a query, like x := a from t."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_query_in_expression:
        Option<RuleConfiguration<pgls_analyser::options::NoQueryInExpression>>,
    #[doc = "A cursor name given as a string in a PL/pgSQL function or DO block, like curs := 'mycursor'."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_refcursor_name: Option<RuleConfiguration<pgls_analyser::options::NoRefcursorName>>,
    #[doc = "RAISE without parameters outside an exception handler."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_reraise_outside_handler:
        Option<RuleConfiguration<pgls_analyser::options::NoReraiseOutsideHandler>>,
    #[doc = "A parameter, variable or label of a PL/pgSQL function or DO block whose name is a reserved keyword of SQL."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_reserved_keyword_names:
        Option<RuleConfiguration<pgls_analyser::options::NoReservedKeywordNames>>,
    #[doc = "A variable of a PL/pgSQL function that has the name of a parameter of the function."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_shadowed_parameters:
        Option<RuleConfiguration<pgls_analyser::options::NoShadowedParameters>>,
    #[doc = "A variable of a PL/pgSQL function or DO block that has the name of a variable of an enclosing block."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_shadowed_variables:
        Option<RuleConfiguration<pgls_analyser::options::NoShadowedVariables>>,
    #[doc = "GET STACKED DIAGNOSTICS outside an exception handler."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_stacked_diagnostics_outside_handler:
        Option<RuleConfiguration<pgls_analyser::options::NoStackedDiagnosticsOutsideHandler>>,
    #[doc = "Transaction control that PL/pgSQL rejects when it runs."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_transaction_control_in_function:
        Option<RuleConfiguration<pgls_analyser::options::NoTransactionControlInFunction>>,
    #[doc = "OUT parameters of a PL/pgSQL function or procedure that its body never assigns."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unassigned_out_parameters:
        Option<RuleConfiguration<pgls_analyser::options::NoUnassignedOutParameters>>,
    #[doc = "A record variable of a PL/pgSQL function or DO block whose fields are used, but that is never assigned."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unassigned_record: Option<RuleConfiguration<pgls_analyser::options::NoUnassignedRecord>>,
    #[doc = "A $n in the SQL of a PL/pgSQL EXECUTE that its USING clause passes no value for."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_undefined_execute_parameters:
        Option<RuleConfiguration<pgls_analyser::options::NoUndefinedExecuteParameters>>,
    #[doc = "Statements that control can never reach in a PL/pgSQL function or DO block."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unreachable_code: Option<RuleConfiguration<pgls_analyser::options::NoUnreachableCode>>,
    #[doc = "Parameters of a PL/pgSQL function or procedure that its body assigns but never reads."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unread_parameters: Option<RuleConfiguration<pgls_analyser::options::NoUnreadParameters>>,
    #[doc = "Variables of a PL/pgSQL function or DO block that are assigned but never read."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unread_variables: Option<RuleConfiguration<pgls_analyser::options::NoUnreadVariables>>,
    #[doc = "A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unsafe_dynamic_sql:
        Option<RuleConfiguration<pgls_analyser::options::NoUnsafeDynamicSql>>,
    #[doc = "A value of the USING clause of a PL/pgSQL EXECUTE that its SQL never reads."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unused_execute_parameters:
        Option<RuleConfiguration<pgls_analyser::options::NoUnusedExecuteParameters>>,
    #[doc = "A format() call passes an argument that its format string never reads."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unused_format_arguments:
        Option<RuleConfiguration<pgls_analyser::options::NoUnusedFormatArguments>>,
    #[doc = "Parameters of a PL/pgSQL function or procedure that its body never uses."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unused_parameters: Option<RuleConfiguration<pgls_analyser::options::NoUnusedParameters>>,
    #[doc = "Variables that a PL/pgSQL function or DO block declares but never uses."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_unused_variables: Option<RuleConfiguration<pgls_analyser::options::NoUnusedVariables>>,
    #[doc = "A statement that writes in a STABLE or IMMUTABLE PL/pgSQL function."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_write_in_stable_function:
        Option<RuleConfiguration<pgls_analyser::options::NoWriteInStableFunction>>,
    #[doc = "An operator exists by name but cannot be resolved for the operand types, or has multiple equally suitable candidates."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_type_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::OperatorTypeMismatch>>,
    #[doc = "A PL/pgSQL function returns a row that doesn't match its declared result."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plpgsql_return_type_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::PlpgsqlReturnTypeMismatch>>,
    #[doc = "A FOREACH loop of a PL/pgSQL function or DO block over a value that isn't an array, or with a loop variable that doesn't match its SLICE."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plpgsql_type_mismatch:
        Option<RuleConfiguration<pgls_analyser::options::PlpgsqlTypeMismatch>>,
    #[doc = "SELECT expr INTO variable without a FROM in a PL/pgSQL function or DO block, where an assignment variable := expr does the same."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_assignment: Option<RuleConfiguration<pgls_analyser::options::PreferAssignment>>,
    #[doc = "Prefer BIGINT over smaller integer types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_big_int: Option<RuleConfiguration<pgls_analyser::options::PreferBigInt>>,
    #[doc = "Prefer using IDENTITY columns over serial columns."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_identity: Option<RuleConfiguration<pgls_analyser::options::PreferIdentity>>,
    #[doc = "Prefer JSONB over JSON types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_jsonb: Option<RuleConfiguration<pgls_analyser::options::PreferJsonb>>,
    #[doc = "A PL/pgSQL function that could be declared STABLE or IMMUTABLE."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_lower_volatility:
        Option<RuleConfiguration<pgls_analyser::options::PreferLowerVolatility>>,
    #[doc = "Prefer statements with guards for robustness in migrations."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_robust_stmts: Option<RuleConfiguration<pgls_analyser::options::PreferRobustStmts>>,
    #[doc = "Prefer using TEXT over VARCHAR(n) types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_text_field: Option<RuleConfiguration<pgls_analyser::options::PreferTextField>>,
    #[doc = "Prefer TIMESTAMPTZ over TIMESTAMP types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_timestamptz: Option<RuleConfiguration<pgls_analyser::options::PreferTimestamptz>>,
    #[doc = "Renaming columns may break existing queries and application code."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renaming_column: Option<RuleConfiguration<pgls_analyser::options::RenamingColumn>>,
    #[doc = "Renaming an object or an enum value may break existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renaming_object: Option<RuleConfiguration<pgls_analyser::options::RenamingObject>>,
    #[doc = "Renaming tables may break existing queries and application code."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renaming_table: Option<RuleConfiguration<pgls_analyser::options::RenamingTable>>,
    #[doc = "Columns in queries should be qualified with their table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_column_qualifier:
        Option<RuleConfiguration<pgls_analyser::options::RequireColumnQualifier>>,
    #[doc = "Detaching a partition without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_detach_partition:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentDetachPartition>>,
    #[doc = "Creating indexes non-concurrently can lock the table for writes."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_index_creation:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentIndexCreation>>,
    #[doc = "Dropping indexes non-concurrently can lock the table for reads."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_index_deletion:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentIndexDeletion>>,
    #[doc = "REFRESH MATERIALIZED VIEW without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_refresh_matview:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentRefreshMatview>>,
    #[doc = "REINDEX without CONCURRENTLY acquires an ACCESS EXCLUSIVE lock on the table."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_reindex:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentReindex>>,
    #[doc = "ALTER TYPE ... ADD VALUE without BEFORE or AFTER appends the value to the end of the enum."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_enum_value_ordering:
        Option<RuleConfiguration<pgls_analyser::options::RequireEnumValueOrdering>>,
    #[doc = "Function calls should be schema-qualified."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_function_schema:
        Option<RuleConfiguration<pgls_analyser::options::RequireFunctionSchema>>,
    #[doc = "A SQL or PL/pgSQL function or procedure without a safe search_path of its own."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_function_search_path:
        Option<RuleConfiguration<pgls_analyser::options::RequireFunctionSearchPath>>,
    #[doc = "Dangerous lock statements should be preceded by SET idle_in_transaction_session_timeout."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_idle_in_transaction_timeout:
        Option<RuleConfiguration<pgls_analyser::options::RequireIdleInTransactionTimeout>>,
    #[doc = "Operators should be schema-qualified."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_operator_schema:
        Option<RuleConfiguration<pgls_analyser::options::RequireOperatorSchema>>,
    #[doc = "Relations in queries should be schema-qualified."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_relation_schema:
        Option<RuleConfiguration<pgls_analyser::options::RequireRelationSchema>>,
    #[doc = "PL/pgSQL functions whose control reaches the end of the body without a RETURN."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_return: Option<RuleConfiguration<pgls_analyser::options::RequireReturn>>,
    #[doc = "A query in PL/pgSQL whose rows go nowhere."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_select_into: Option<RuleConfiguration<pgls_analyser::options::RequireSelectInto>>,
    #[doc = "Validating a constraint in the same transaction it was added as NOT VALID defeats the purpose."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_separate_constraint_validation:
        Option<RuleConfiguration<pgls_analyser::options::RequireSeparateConstraintValidation>>,
    #[doc = "Dangerous lock statements should be preceded by SET statement_timeout."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_statement_timeout:
        Option<RuleConfiguration<pgls_analyser::options::RequireStatementTimeout>>,
    #[doc = "Table names in DDL should be schema-qualified."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_table_schema: Option<RuleConfiguration<pgls_analyser::options::RequireTableSchema>>,
    #[doc = "Type names should be schema-qualified."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_type_schema: Option<RuleConfiguration<pgls_analyser::options::RequireTypeSchema>>,
    #[doc = "Running additional statements while holding an ACCESS EXCLUSIVE lock blocks all table access."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_statement_while_holding_access_exclusive: Option<
        RuleConfiguration<pgls_analyser::options::RunningStatementWhileHoldingAccessExclusive>,
    >,
    #[doc = "Detects problematic transaction nesting that could lead to unexpected behavior."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transaction_nesting: Option<RuleConfiguration<pgls_analyser::options::TransactionNesting>>,
    #[doc = "A column does not exist on the relation or record it is taken from."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_column: Option<RuleConfiguration<pgls_analyser::options::UnknownColumn>>,
    #[doc = "No function with this name accepts this number of arguments."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_function: Option<RuleConfiguration<pgls_analyser::options::UnknownFunction>>,
    #[doc = "A table, view, or materialized view does not exist."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_relation: Option<RuleConfiguration<pgls_analyser::options::UnknownRelation>>,
    #[doc = "A schema does not exist."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_schema: Option<RuleConfiguration<pgls_analyser::options::UnknownSchema>>,
    #[doc = "A type does not exist."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_type: Option<RuleConfiguration<pgls_analyser::options::UnknownType>>,
    #[doc = "A query in an IMMUTABLE or STABLE function that is more volatile than the function."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volatility_mismatch: Option<RuleConfiguration<pgls_analyser::options::VolatilityMismatch>>,
    #[doc = r" Deprecated: configure rules directly in `linter.rules`, and groups in"]
    #[doc = r" `linter.groups`."]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[deprecated = "Configure rules directly in `linter.rules`, and groups in `linter.groups`."]
    pub safety: Option<LegacySafetyRules>,
}
impl Rules {
    #[doc = r" The level configured for a rule, if any."]
    pub fn rule_level(&self, rule: &str) -> Option<RulePlainConfiguration> {
        match rule {
            "addSerialColumn" => self
                .add_serial_column
                .as_ref()
                .map(RuleConfiguration::level),
            "addingFieldWithDefault" => self
                .adding_field_with_default
                .as_ref()
                .map(RuleConfiguration::level),
            "addingForeignKeyConstraint" => self
                .adding_foreign_key_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "addingNotNullField" => self
                .adding_not_null_field
                .as_ref()
                .map(RuleConfiguration::level),
            "addingPrimaryKeyConstraint" => self
                .adding_primary_key_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "addingRequiredField" => self
                .adding_required_field
                .as_ref()
                .map(RuleConfiguration::level),
            "ambiguousColumn" => self.ambiguous_column.as_ref().map(RuleConfiguration::level),
            "assignmentTypeMismatch" => self
                .assignment_type_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAddingExclusionConstraint" => self
                .avoid_adding_exclusion_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAlterEnumAddValue" => self
                .avoid_alter_enum_add_value
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAttachingPartition" => self
                .avoid_attaching_partition
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidCreateTrigger" => self
                .avoid_create_trigger
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidEnableDisableTrigger" => self
                .avoid_enable_disable_trigger
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidWideLockWindow" => self
                .avoid_wide_lock_window
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterDatabaseOptions" => self
                .ban_alter_database_options
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterDomainWithAddConstraint" => self
                .ban_alter_domain_with_add_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterExtension" => self
                .ban_alter_extension
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterFunctionOptions" => self
                .ban_alter_function_options
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterGeneratedExpression" => self
                .ban_alter_generated_expression
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterIdentity" => self
                .ban_alter_identity
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterPolicyCondition" => self
                .ban_alter_policy_condition
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterPolicyRoles" => self
                .ban_alter_policy_roles
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterRoleOptions" => self
                .ban_alter_role_options
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterRowLevelSecurity" => self
                .ban_alter_row_level_security
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterSystemOptions" => self
                .ban_alter_system_options
                .as_ref()
                .map(RuleConfiguration::level),
            "banAlterViewOptions" => self
                .ban_alter_view_options
                .as_ref()
                .map(RuleConfiguration::level),
            "banCharField" => self.ban_char_field.as_ref().map(RuleConfiguration::level),
            "banConcurrentIndexCreationInTransaction" => self
                .ban_concurrent_index_creation_in_transaction
                .as_ref()
                .map(RuleConfiguration::level),
            "banCreateDomainWithConstraint" => self
                .ban_create_domain_with_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "banDeleteWithoutWhere" => self
                .ban_delete_without_where
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropColumn" => self.ban_drop_column.as_ref().map(RuleConfiguration::level),
            "banDropConstraint" => self
                .ban_drop_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropDatabase" => self
                .ban_drop_database
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropDefault" => self.ban_drop_default.as_ref().map(RuleConfiguration::level),
            "banDropDomain" => self.ban_drop_domain.as_ref().map(RuleConfiguration::level),
            "banDropExtension" => self
                .ban_drop_extension
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropFunction" => self
                .ban_drop_function
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropGeneratedExpression" => self
                .ban_drop_generated_expression
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropNotNull" => self
                .ban_drop_not_null
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropPolicy" => self.ban_drop_policy.as_ref().map(RuleConfiguration::level),
            "banDropSchema" => self.ban_drop_schema.as_ref().map(RuleConfiguration::level),
            "banDropSequence" => self
                .ban_drop_sequence
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropTable" => self.ban_drop_table.as_ref().map(RuleConfiguration::level),
            "banDropTrigger" => self.ban_drop_trigger.as_ref().map(RuleConfiguration::level),
            "banDropType" => self.ban_drop_type.as_ref().map(RuleConfiguration::level),
            "banDropView" => self.ban_drop_view.as_ref().map(RuleConfiguration::level),
            "banDuplicateColumnAssignments" => self
                .ban_duplicate_column_assignments
                .as_ref()
                .map(RuleConfiguration::level),
            "banNonTransactionalStatementInTransaction" => self
                .ban_non_transactional_statement_in_transaction
                .as_ref()
                .map(RuleConfiguration::level),
            "banReplaceViewFunction" => self
                .ban_replace_view_function
                .as_ref()
                .map(RuleConfiguration::level),
            "banReplicaIdentity" => self
                .ban_replica_identity
                .as_ref()
                .map(RuleConfiguration::level),
            "banSetSchema" => self.ban_set_schema.as_ref().map(RuleConfiguration::level),
            "banTruncate" => self.ban_truncate.as_ref().map(RuleConfiguration::level),
            "banTruncateCascade" => self
                .ban_truncate_cascade
                .as_ref()
                .map(RuleConfiguration::level),
            "banUncommittedTransaction" => self
                .ban_uncommitted_transaction
                .as_ref()
                .map(RuleConfiguration::level),
            "banUpdateWithoutWhere" => self
                .ban_update_without_where
                .as_ref()
                .map(RuleConfiguration::level),
            "banVacuumFull" => self.ban_vacuum_full.as_ref().map(RuleConfiguration::level),
            "changingColumnType" => self
                .changing_column_type
                .as_ref()
                .map(RuleConfiguration::level),
            "constraintMissingNotValid" => self
                .constraint_missing_not_valid
                .as_ref()
                .map(RuleConfiguration::level),
            "creatingEnum" => self.creating_enum.as_ref().map(RuleConfiguration::level),
            "disallowUniqueConstraint" => self
                .disallow_unique_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "functionArgumentMismatch" => self
                .function_argument_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "functionReturnTypeMismatch" => self
                .function_return_type_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "generatedColumnAssignment" => self
                .generated_column_assignment
                .as_ref()
                .map(RuleConfiguration::level),
            "identifierTooLong" => self
                .identifier_too_long
                .as_ref()
                .map(RuleConfiguration::level),
            "insertColumnMismatch" => self
                .insert_column_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "intoTargetMismatch" => self
                .into_target_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "invalidCallArgument" => self
                .invalid_call_argument
                .as_ref()
                .map(RuleConfiguration::level),
            "invalidCast" => self.invalid_cast.as_ref().map(RuleConfiguration::level),
            "invalidDropTypeSignature" => self
                .invalid_drop_type_signature
                .as_ref()
                .map(RuleConfiguration::level),
            "invalidFormatString" => self
                .invalid_format_string
                .as_ref()
                .map(RuleConfiguration::level),
            "invalidMerge" => self.invalid_merge.as_ref().map(RuleConfiguration::level),
            "invalidSelectInto" => self
                .invalid_select_into
                .as_ref()
                .map(RuleConfiguration::level),
            "invalidSequenceReference" => self
                .invalid_sequence_reference
                .as_ref()
                .map(RuleConfiguration::level),
            "lockTimeoutWarning" => self
                .lock_timeout_warning
                .as_ref()
                .map(RuleConfiguration::level),
            "missingFromClauseEntry" => self
                .missing_from_clause_entry
                .as_ref()
                .map(RuleConfiguration::level),
            "multipleAlterTable" => self
                .multiple_alter_table
                .as_ref()
                .map(RuleConfiguration::level),
            "noAutomaticVariableAssignment" => self
                .no_automatic_variable_assignment
                .as_ref()
                .map(RuleConfiguration::level),
            "noCompositeOutParameter" => self
                .no_composite_out_parameter
                .as_ref()
                .map(RuleConfiguration::level),
            "noConstantAssignment" => self
                .no_constant_assignment
                .as_ref()
                .map(RuleConfiguration::level),
            "noConstantExecute" => self
                .no_constant_execute
                .as_ref()
                .map(RuleConfiguration::level),
            "noCopyClientInFunction" => self
                .no_copy_client_in_function
                .as_ref()
                .map(RuleConfiguration::level),
            "noImplicitAssignmentCast" => self
                .no_implicit_assignment_cast
                .as_ref()
                .map(RuleConfiguration::level),
            "noIntoWithoutReturning" => self
                .no_into_without_returning
                .as_ref()
                .map(RuleConfiguration::level),
            "noLabeledExpression" => self
                .no_labeled_expression
                .as_ref()
                .map(RuleConfiguration::level),
            "noMultiColumnExpression" => self
                .no_multi_column_expression
                .as_ref()
                .map(RuleConfiguration::level),
            "noQueryInExpression" => self
                .no_query_in_expression
                .as_ref()
                .map(RuleConfiguration::level),
            "noRefcursorName" => self
                .no_refcursor_name
                .as_ref()
                .map(RuleConfiguration::level),
            "noReraiseOutsideHandler" => self
                .no_reraise_outside_handler
                .as_ref()
                .map(RuleConfiguration::level),
            "noReservedKeywordNames" => self
                .no_reserved_keyword_names
                .as_ref()
                .map(RuleConfiguration::level),
            "noShadowedParameters" => self
                .no_shadowed_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noShadowedVariables" => self
                .no_shadowed_variables
                .as_ref()
                .map(RuleConfiguration::level),
            "noStackedDiagnosticsOutsideHandler" => self
                .no_stacked_diagnostics_outside_handler
                .as_ref()
                .map(RuleConfiguration::level),
            "noTransactionControlInFunction" => self
                .no_transaction_control_in_function
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnassignedOutParameters" => self
                .no_unassigned_out_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnassignedRecord" => self
                .no_unassigned_record
                .as_ref()
                .map(RuleConfiguration::level),
            "noUndefinedExecuteParameters" => self
                .no_undefined_execute_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnreachableCode" => self
                .no_unreachable_code
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnreadParameters" => self
                .no_unread_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnreadVariables" => self
                .no_unread_variables
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnsafeDynamicSql" => self
                .no_unsafe_dynamic_sql
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnusedExecuteParameters" => self
                .no_unused_execute_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnusedFormatArguments" => self
                .no_unused_format_arguments
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnusedParameters" => self
                .no_unused_parameters
                .as_ref()
                .map(RuleConfiguration::level),
            "noUnusedVariables" => self
                .no_unused_variables
                .as_ref()
                .map(RuleConfiguration::level),
            "noWriteInStableFunction" => self
                .no_write_in_stable_function
                .as_ref()
                .map(RuleConfiguration::level),
            "operatorTypeMismatch" => self
                .operator_type_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "plpgsqlReturnTypeMismatch" => self
                .plpgsql_return_type_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "plpgsqlTypeMismatch" => self
                .plpgsql_type_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            "preferAssignment" => self
                .prefer_assignment
                .as_ref()
                .map(RuleConfiguration::level),
            "preferBigInt" => self.prefer_big_int.as_ref().map(RuleConfiguration::level),
            "preferIdentity" => self.prefer_identity.as_ref().map(RuleConfiguration::level),
            "preferJsonb" => self.prefer_jsonb.as_ref().map(RuleConfiguration::level),
            "preferLowerVolatility" => self
                .prefer_lower_volatility
                .as_ref()
                .map(RuleConfiguration::level),
            "preferRobustStmts" => self
                .prefer_robust_stmts
                .as_ref()
                .map(RuleConfiguration::level),
            "preferTextField" => self
                .prefer_text_field
                .as_ref()
                .map(RuleConfiguration::level),
            "preferTimestamptz" => self
                .prefer_timestamptz
                .as_ref()
                .map(RuleConfiguration::level),
            "renamingColumn" => self.renaming_column.as_ref().map(RuleConfiguration::level),
            "renamingObject" => self.renaming_object.as_ref().map(RuleConfiguration::level),
            "renamingTable" => self.renaming_table.as_ref().map(RuleConfiguration::level),
            "requireColumnQualifier" => self
                .require_column_qualifier
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentDetachPartition" => self
                .require_concurrent_detach_partition
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentIndexCreation" => self
                .require_concurrent_index_creation
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentIndexDeletion" => self
                .require_concurrent_index_deletion
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentRefreshMatview" => self
                .require_concurrent_refresh_matview
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentReindex" => self
                .require_concurrent_reindex
                .as_ref()
                .map(RuleConfiguration::level),
            "requireEnumValueOrdering" => self
                .require_enum_value_ordering
                .as_ref()
                .map(RuleConfiguration::level),
            "requireFunctionSchema" => self
                .require_function_schema
                .as_ref()
                .map(RuleConfiguration::level),
            "requireFunctionSearchPath" => self
                .require_function_search_path
                .as_ref()
                .map(RuleConfiguration::level),
            "requireIdleInTransactionTimeout" => self
                .require_idle_in_transaction_timeout
                .as_ref()
                .map(RuleConfiguration::level),
            "requireOperatorSchema" => self
                .require_operator_schema
                .as_ref()
                .map(RuleConfiguration::level),
            "requireRelationSchema" => self
                .require_relation_schema
                .as_ref()
                .map(RuleConfiguration::level),
            "requireReturn" => self.require_return.as_ref().map(RuleConfiguration::level),
            "requireSelectInto" => self
                .require_select_into
                .as_ref()
                .map(RuleConfiguration::level),
            "requireSeparateConstraintValidation" => self
                .require_separate_constraint_validation
                .as_ref()
                .map(RuleConfiguration::level),
            "requireStatementTimeout" => self
                .require_statement_timeout
                .as_ref()
                .map(RuleConfiguration::level),
            "requireTableSchema" => self
                .require_table_schema
                .as_ref()
                .map(RuleConfiguration::level),
            "requireTypeSchema" => self
                .require_type_schema
                .as_ref()
                .map(RuleConfiguration::level),
            "runningStatementWhileHoldingAccessExclusive" => self
                .running_statement_while_holding_access_exclusive
                .as_ref()
                .map(RuleConfiguration::level),
            "transactionNesting" => self
                .transaction_nesting
                .as_ref()
                .map(RuleConfiguration::level),
            "unknownColumn" => self.unknown_column.as_ref().map(RuleConfiguration::level),
            "unknownFunction" => self.unknown_function.as_ref().map(RuleConfiguration::level),
            "unknownRelation" => self.unknown_relation.as_ref().map(RuleConfiguration::level),
            "unknownSchema" => self.unknown_schema.as_ref().map(RuleConfiguration::level),
            "unknownType" => self.unknown_type.as_ref().map(RuleConfiguration::level),
            "volatilityMismatch" => self
                .volatility_mismatch
                .as_ref()
                .map(RuleConfiguration::level),
            _ => None,
        }
    }
    #[doc = r" The options configured for a rule, if any."]
    pub fn rule_options(&self, rule: &str) -> Option<RuleOptions> {
        match rule {
            "addSerialColumn" => self
                .add_serial_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingFieldWithDefault" => self
                .adding_field_with_default
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingForeignKeyConstraint" => self
                .adding_foreign_key_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingNotNullField" => self
                .adding_not_null_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingPrimaryKeyConstraint" => self
                .adding_primary_key_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingRequiredField" => self
                .adding_required_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "ambiguousColumn" => self
                .ambiguous_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "assignmentTypeMismatch" => self
                .assignment_type_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAddingExclusionConstraint" => self
                .avoid_adding_exclusion_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAlterEnumAddValue" => self
                .avoid_alter_enum_add_value
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAttachingPartition" => self
                .avoid_attaching_partition
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidCreateTrigger" => self
                .avoid_create_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidEnableDisableTrigger" => self
                .avoid_enable_disable_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidWideLockWindow" => self
                .avoid_wide_lock_window
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterDatabaseOptions" => self
                .ban_alter_database_options
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterDomainWithAddConstraint" => self
                .ban_alter_domain_with_add_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterExtension" => self
                .ban_alter_extension
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterFunctionOptions" => self
                .ban_alter_function_options
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterGeneratedExpression" => self
                .ban_alter_generated_expression
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterIdentity" => self
                .ban_alter_identity
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterPolicyCondition" => self
                .ban_alter_policy_condition
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterPolicyRoles" => self
                .ban_alter_policy_roles
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterRoleOptions" => self
                .ban_alter_role_options
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterRowLevelSecurity" => self
                .ban_alter_row_level_security
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterSystemOptions" => self
                .ban_alter_system_options
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banAlterViewOptions" => self
                .ban_alter_view_options
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banCharField" => self
                .ban_char_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banConcurrentIndexCreationInTransaction" => self
                .ban_concurrent_index_creation_in_transaction
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banCreateDomainWithConstraint" => self
                .ban_create_domain_with_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDeleteWithoutWhere" => self
                .ban_delete_without_where
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropColumn" => self
                .ban_drop_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropConstraint" => self
                .ban_drop_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropDatabase" => self
                .ban_drop_database
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropDefault" => self
                .ban_drop_default
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropDomain" => self
                .ban_drop_domain
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropExtension" => self
                .ban_drop_extension
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropFunction" => self
                .ban_drop_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropGeneratedExpression" => self
                .ban_drop_generated_expression
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropNotNull" => self
                .ban_drop_not_null
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropPolicy" => self
                .ban_drop_policy
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropSchema" => self
                .ban_drop_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropSequence" => self
                .ban_drop_sequence
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropTable" => self
                .ban_drop_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropTrigger" => self
                .ban_drop_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropType" => self
                .ban_drop_type
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropView" => self
                .ban_drop_view
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDuplicateColumnAssignments" => self
                .ban_duplicate_column_assignments
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banNonTransactionalStatementInTransaction" => self
                .ban_non_transactional_statement_in_transaction
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banReplaceViewFunction" => self
                .ban_replace_view_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banReplicaIdentity" => self
                .ban_replica_identity
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banSetSchema" => self
                .ban_set_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banTruncate" => self
                .ban_truncate
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banTruncateCascade" => self
                .ban_truncate_cascade
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banUncommittedTransaction" => self
                .ban_uncommitted_transaction
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banUpdateWithoutWhere" => self
                .ban_update_without_where
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banVacuumFull" => self
                .ban_vacuum_full
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "changingColumnType" => self
                .changing_column_type
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "constraintMissingNotValid" => self
                .constraint_missing_not_valid
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "creatingEnum" => self
                .creating_enum
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "disallowUniqueConstraint" => self
                .disallow_unique_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "functionArgumentMismatch" => self
                .function_argument_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "functionReturnTypeMismatch" => self
                .function_return_type_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "generatedColumnAssignment" => self
                .generated_column_assignment
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "identifierTooLong" => self
                .identifier_too_long
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "insertColumnMismatch" => self
                .insert_column_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "intoTargetMismatch" => self
                .into_target_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidCallArgument" => self
                .invalid_call_argument
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidCast" => self
                .invalid_cast
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidDropTypeSignature" => self
                .invalid_drop_type_signature
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidFormatString" => self
                .invalid_format_string
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidMerge" => self
                .invalid_merge
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidSelectInto" => self
                .invalid_select_into
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "invalidSequenceReference" => self
                .invalid_sequence_reference
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "lockTimeoutWarning" => self
                .lock_timeout_warning
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "missingFromClauseEntry" => self
                .missing_from_clause_entry
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "multipleAlterTable" => self
                .multiple_alter_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noAutomaticVariableAssignment" => self
                .no_automatic_variable_assignment
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noCompositeOutParameter" => self
                .no_composite_out_parameter
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noConstantAssignment" => self
                .no_constant_assignment
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noConstantExecute" => self
                .no_constant_execute
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noCopyClientInFunction" => self
                .no_copy_client_in_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noImplicitAssignmentCast" => self
                .no_implicit_assignment_cast
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noIntoWithoutReturning" => self
                .no_into_without_returning
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noLabeledExpression" => self
                .no_labeled_expression
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noMultiColumnExpression" => self
                .no_multi_column_expression
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noQueryInExpression" => self
                .no_query_in_expression
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noRefcursorName" => self
                .no_refcursor_name
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noReraiseOutsideHandler" => self
                .no_reraise_outside_handler
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noReservedKeywordNames" => self
                .no_reserved_keyword_names
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noShadowedParameters" => self
                .no_shadowed_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noShadowedVariables" => self
                .no_shadowed_variables
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noStackedDiagnosticsOutsideHandler" => self
                .no_stacked_diagnostics_outside_handler
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noTransactionControlInFunction" => self
                .no_transaction_control_in_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnassignedOutParameters" => self
                .no_unassigned_out_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnassignedRecord" => self
                .no_unassigned_record
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUndefinedExecuteParameters" => self
                .no_undefined_execute_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnreachableCode" => self
                .no_unreachable_code
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnreadParameters" => self
                .no_unread_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnreadVariables" => self
                .no_unread_variables
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnsafeDynamicSql" => self
                .no_unsafe_dynamic_sql
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnusedExecuteParameters" => self
                .no_unused_execute_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnusedFormatArguments" => self
                .no_unused_format_arguments
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnusedParameters" => self
                .no_unused_parameters
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noUnusedVariables" => self
                .no_unused_variables
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "noWriteInStableFunction" => self
                .no_write_in_stable_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "operatorTypeMismatch" => self
                .operator_type_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "plpgsqlReturnTypeMismatch" => self
                .plpgsql_return_type_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "plpgsqlTypeMismatch" => self
                .plpgsql_type_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferAssignment" => self
                .prefer_assignment
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferBigInt" => self
                .prefer_big_int
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferIdentity" => self
                .prefer_identity
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferJsonb" => self
                .prefer_jsonb
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferLowerVolatility" => self
                .prefer_lower_volatility
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferRobustStmts" => self
                .prefer_robust_stmts
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferTextField" => self
                .prefer_text_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferTimestamptz" => self
                .prefer_timestamptz
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "renamingColumn" => self
                .renaming_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "renamingObject" => self
                .renaming_object
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "renamingTable" => self
                .renaming_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireColumnQualifier" => self
                .require_column_qualifier
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentDetachPartition" => self
                .require_concurrent_detach_partition
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentIndexCreation" => self
                .require_concurrent_index_creation
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentIndexDeletion" => self
                .require_concurrent_index_deletion
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentRefreshMatview" => self
                .require_concurrent_refresh_matview
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentReindex" => self
                .require_concurrent_reindex
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireEnumValueOrdering" => self
                .require_enum_value_ordering
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireFunctionSchema" => self
                .require_function_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireFunctionSearchPath" => self
                .require_function_search_path
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireIdleInTransactionTimeout" => self
                .require_idle_in_transaction_timeout
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireOperatorSchema" => self
                .require_operator_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireRelationSchema" => self
                .require_relation_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireReturn" => self
                .require_return
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireSelectInto" => self
                .require_select_into
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireSeparateConstraintValidation" => self
                .require_separate_constraint_validation
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireStatementTimeout" => self
                .require_statement_timeout
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireTableSchema" => self
                .require_table_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireTypeSchema" => self
                .require_type_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "runningStatementWhileHoldingAccessExclusive" => self
                .running_statement_while_holding_access_exclusive
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "transactionNesting" => self
                .transaction_nesting
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "unknownColumn" => self
                .unknown_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "unknownFunction" => self
                .unknown_function
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "unknownRelation" => self
                .unknown_relation
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "unknownSchema" => self
                .unknown_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "unknownType" => self
                .unknown_type
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "volatilityMismatch" => self
                .volatility_mismatch
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            _ => None,
        }
    }
}
#[doc = r" The former `linter.rules.safety` group, which contained all rules at the time."]
#[derive(Clone, Debug, Default, Deserialize, Eq, Merge, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "Safety"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LegacySafetyRules {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_serial_column: Option<RuleConfiguration<pgls_analyser::options::AddSerialColumn>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_field_with_default:
        Option<RuleConfiguration<pgls_analyser::options::AddingFieldWithDefault>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_foreign_key_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AddingForeignKeyConstraint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_not_null_field:
        Option<RuleConfiguration<pgls_analyser::options::AddingNotNullField>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_primary_key_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AddingPrimaryKeyConstraint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adding_required_field:
        Option<RuleConfiguration<pgls_analyser::options::AddingRequiredField>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_adding_exclusion_constraint:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAddingExclusionConstraint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_alter_enum_add_value:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAlterEnumAddValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_attaching_partition:
        Option<RuleConfiguration<pgls_analyser::options::AvoidAttachingPartition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_create_trigger: Option<RuleConfiguration<pgls_analyser::options::AvoidCreateTrigger>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_enable_disable_trigger:
        Option<RuleConfiguration<pgls_analyser::options::AvoidEnableDisableTrigger>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_wide_lock_window:
        Option<RuleConfiguration<pgls_analyser::options::AvoidWideLockWindow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_char_field: Option<RuleConfiguration<pgls_analyser::options::BanCharField>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_concurrent_index_creation_in_transaction:
        Option<RuleConfiguration<pgls_analyser::options::BanConcurrentIndexCreationInTransaction>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_delete_without_where:
        Option<RuleConfiguration<pgls_analyser::options::BanDeleteWithoutWhere>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_column: Option<RuleConfiguration<pgls_analyser::options::BanDropColumn>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_database: Option<RuleConfiguration<pgls_analyser::options::BanDropDatabase>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_not_null: Option<RuleConfiguration<pgls_analyser::options::BanDropNotNull>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_schema: Option<RuleConfiguration<pgls_analyser::options::BanDropSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_table: Option<RuleConfiguration<pgls_analyser::options::BanDropTable>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_drop_trigger: Option<RuleConfiguration<pgls_analyser::options::BanDropTrigger>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_truncate: Option<RuleConfiguration<pgls_analyser::options::BanTruncate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_truncate_cascade: Option<RuleConfiguration<pgls_analyser::options::BanTruncateCascade>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_update_without_where:
        Option<RuleConfiguration<pgls_analyser::options::BanUpdateWithoutWhere>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ban_vacuum_full: Option<RuleConfiguration<pgls_analyser::options::BanVacuumFull>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changing_column_type: Option<RuleConfiguration<pgls_analyser::options::ChangingColumnType>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint_missing_not_valid:
        Option<RuleConfiguration<pgls_analyser::options::ConstraintMissingNotValid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creating_enum: Option<RuleConfiguration<pgls_analyser::options::CreatingEnum>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disallow_unique_constraint:
        Option<RuleConfiguration<pgls_analyser::options::DisallowUniqueConstraint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_timeout_warning: Option<RuleConfiguration<pgls_analyser::options::LockTimeoutWarning>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiple_alter_table: Option<RuleConfiguration<pgls_analyser::options::MultipleAlterTable>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_big_int: Option<RuleConfiguration<pgls_analyser::options::PreferBigInt>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_identity: Option<RuleConfiguration<pgls_analyser::options::PreferIdentity>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_jsonb: Option<RuleConfiguration<pgls_analyser::options::PreferJsonb>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_robust_stmts: Option<RuleConfiguration<pgls_analyser::options::PreferRobustStmts>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_text_field: Option<RuleConfiguration<pgls_analyser::options::PreferTextField>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_timestamptz: Option<RuleConfiguration<pgls_analyser::options::PreferTimestamptz>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renaming_column: Option<RuleConfiguration<pgls_analyser::options::RenamingColumn>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renaming_table: Option<RuleConfiguration<pgls_analyser::options::RenamingTable>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_detach_partition:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentDetachPartition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_index_creation:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentIndexCreation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_index_deletion:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentIndexDeletion>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_refresh_matview:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentRefreshMatview>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_concurrent_reindex:
        Option<RuleConfiguration<pgls_analyser::options::RequireConcurrentReindex>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_idle_in_transaction_timeout:
        Option<RuleConfiguration<pgls_analyser::options::RequireIdleInTransactionTimeout>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_separate_constraint_validation:
        Option<RuleConfiguration<pgls_analyser::options::RequireSeparateConstraintValidation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_statement_timeout:
        Option<RuleConfiguration<pgls_analyser::options::RequireStatementTimeout>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_statement_while_holding_access_exclusive: Option<
        RuleConfiguration<pgls_analyser::options::RunningStatementWhileHoldingAccessExclusive>,
    >,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transaction_nesting: Option<RuleConfiguration<pgls_analyser::options::TransactionNesting>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrent_refresh_matview_lock: Option<RuleConfiguration<()>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_bigint_over_int: Option<RuleConfiguration<()>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_bigint_over_smallint: Option<RuleConfiguration<()>>,
}
impl LegacySafetyRules {
    #[doc = r" The level configured for a rule, if any."]
    pub fn rule_level(&self, rule: &str) -> Option<RulePlainConfiguration> {
        match rule {
            "addSerialColumn" => self
                .add_serial_column
                .as_ref()
                .map(RuleConfiguration::level),
            "addingFieldWithDefault" => self
                .adding_field_with_default
                .as_ref()
                .map(RuleConfiguration::level),
            "addingForeignKeyConstraint" => self
                .adding_foreign_key_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "addingNotNullField" => self
                .adding_not_null_field
                .as_ref()
                .map(RuleConfiguration::level),
            "addingPrimaryKeyConstraint" => self
                .adding_primary_key_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "addingRequiredField" => self
                .adding_required_field
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAddingExclusionConstraint" => self
                .avoid_adding_exclusion_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAlterEnumAddValue" => self
                .avoid_alter_enum_add_value
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidAttachingPartition" => self
                .avoid_attaching_partition
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidCreateTrigger" => self
                .avoid_create_trigger
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidEnableDisableTrigger" => self
                .avoid_enable_disable_trigger
                .as_ref()
                .map(RuleConfiguration::level),
            "avoidWideLockWindow" => self
                .avoid_wide_lock_window
                .as_ref()
                .map(RuleConfiguration::level),
            "banCharField" => self.ban_char_field.as_ref().map(RuleConfiguration::level),
            "banConcurrentIndexCreationInTransaction" => self
                .ban_concurrent_index_creation_in_transaction
                .as_ref()
                .map(RuleConfiguration::level),
            "banDeleteWithoutWhere" => self
                .ban_delete_without_where
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropColumn" => self.ban_drop_column.as_ref().map(RuleConfiguration::level),
            "banDropDatabase" => self
                .ban_drop_database
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropNotNull" => self
                .ban_drop_not_null
                .as_ref()
                .map(RuleConfiguration::level),
            "banDropSchema" => self.ban_drop_schema.as_ref().map(RuleConfiguration::level),
            "banDropTable" => self.ban_drop_table.as_ref().map(RuleConfiguration::level),
            "banDropTrigger" => self.ban_drop_trigger.as_ref().map(RuleConfiguration::level),
            "banTruncate" => self.ban_truncate.as_ref().map(RuleConfiguration::level),
            "banTruncateCascade" => self
                .ban_truncate_cascade
                .as_ref()
                .map(RuleConfiguration::level),
            "banUpdateWithoutWhere" => self
                .ban_update_without_where
                .as_ref()
                .map(RuleConfiguration::level),
            "banVacuumFull" => self.ban_vacuum_full.as_ref().map(RuleConfiguration::level),
            "changingColumnType" => self
                .changing_column_type
                .as_ref()
                .map(RuleConfiguration::level),
            "constraintMissingNotValid" => self
                .constraint_missing_not_valid
                .as_ref()
                .map(RuleConfiguration::level),
            "creatingEnum" => self.creating_enum.as_ref().map(RuleConfiguration::level),
            "disallowUniqueConstraint" => self
                .disallow_unique_constraint
                .as_ref()
                .map(RuleConfiguration::level),
            "lockTimeoutWarning" => self
                .lock_timeout_warning
                .as_ref()
                .map(RuleConfiguration::level),
            "multipleAlterTable" => self
                .multiple_alter_table
                .as_ref()
                .map(RuleConfiguration::level),
            "preferBigInt" => self.prefer_big_int.as_ref().map(RuleConfiguration::level),
            "preferIdentity" => self.prefer_identity.as_ref().map(RuleConfiguration::level),
            "preferJsonb" => self.prefer_jsonb.as_ref().map(RuleConfiguration::level),
            "preferRobustStmts" => self
                .prefer_robust_stmts
                .as_ref()
                .map(RuleConfiguration::level),
            "preferTextField" => self
                .prefer_text_field
                .as_ref()
                .map(RuleConfiguration::level),
            "preferTimestamptz" => self
                .prefer_timestamptz
                .as_ref()
                .map(RuleConfiguration::level),
            "renamingColumn" => self.renaming_column.as_ref().map(RuleConfiguration::level),
            "renamingTable" => self.renaming_table.as_ref().map(RuleConfiguration::level),
            "requireConcurrentDetachPartition" => self
                .require_concurrent_detach_partition
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentIndexCreation" => self
                .require_concurrent_index_creation
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentIndexDeletion" => self
                .require_concurrent_index_deletion
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentRefreshMatview" => self
                .require_concurrent_refresh_matview
                .as_ref()
                .map(RuleConfiguration::level),
            "requireConcurrentReindex" => self
                .require_concurrent_reindex
                .as_ref()
                .map(RuleConfiguration::level),
            "requireIdleInTransactionTimeout" => self
                .require_idle_in_transaction_timeout
                .as_ref()
                .map(RuleConfiguration::level),
            "requireSeparateConstraintValidation" => self
                .require_separate_constraint_validation
                .as_ref()
                .map(RuleConfiguration::level),
            "requireStatementTimeout" => self
                .require_statement_timeout
                .as_ref()
                .map(RuleConfiguration::level),
            "runningStatementWhileHoldingAccessExclusive" => self
                .running_statement_while_holding_access_exclusive
                .as_ref()
                .map(RuleConfiguration::level),
            "transactionNesting" => self
                .transaction_nesting
                .as_ref()
                .map(RuleConfiguration::level),
            "concurrentRefreshMatviewLock" => self
                .concurrent_refresh_matview_lock
                .as_ref()
                .map(RuleConfiguration::level),
            "preferBigintOverInt" => self
                .prefer_bigint_over_int
                .as_ref()
                .map(RuleConfiguration::level),
            "preferBigintOverSmallint" => self
                .prefer_bigint_over_smallint
                .as_ref()
                .map(RuleConfiguration::level),
            _ => None,
        }
    }
    #[doc = r" The options configured for a rule, if any."]
    pub fn rule_options(&self, rule: &str) -> Option<RuleOptions> {
        match rule {
            "addSerialColumn" => self
                .add_serial_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingFieldWithDefault" => self
                .adding_field_with_default
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingForeignKeyConstraint" => self
                .adding_foreign_key_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingNotNullField" => self
                .adding_not_null_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingPrimaryKeyConstraint" => self
                .adding_primary_key_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "addingRequiredField" => self
                .adding_required_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAddingExclusionConstraint" => self
                .avoid_adding_exclusion_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAlterEnumAddValue" => self
                .avoid_alter_enum_add_value
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidAttachingPartition" => self
                .avoid_attaching_partition
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidCreateTrigger" => self
                .avoid_create_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidEnableDisableTrigger" => self
                .avoid_enable_disable_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "avoidWideLockWindow" => self
                .avoid_wide_lock_window
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banCharField" => self
                .ban_char_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banConcurrentIndexCreationInTransaction" => self
                .ban_concurrent_index_creation_in_transaction
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDeleteWithoutWhere" => self
                .ban_delete_without_where
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropColumn" => self
                .ban_drop_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropDatabase" => self
                .ban_drop_database
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropNotNull" => self
                .ban_drop_not_null
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropSchema" => self
                .ban_drop_schema
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropTable" => self
                .ban_drop_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banDropTrigger" => self
                .ban_drop_trigger
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banTruncate" => self
                .ban_truncate
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banTruncateCascade" => self
                .ban_truncate_cascade
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banUpdateWithoutWhere" => self
                .ban_update_without_where
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "banVacuumFull" => self
                .ban_vacuum_full
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "changingColumnType" => self
                .changing_column_type
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "constraintMissingNotValid" => self
                .constraint_missing_not_valid
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "creatingEnum" => self
                .creating_enum
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "disallowUniqueConstraint" => self
                .disallow_unique_constraint
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "lockTimeoutWarning" => self
                .lock_timeout_warning
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "multipleAlterTable" => self
                .multiple_alter_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferBigInt" => self
                .prefer_big_int
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferIdentity" => self
                .prefer_identity
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferJsonb" => self
                .prefer_jsonb
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferRobustStmts" => self
                .prefer_robust_stmts
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferTextField" => self
                .prefer_text_field
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "preferTimestamptz" => self
                .prefer_timestamptz
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "renamingColumn" => self
                .renaming_column
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "renamingTable" => self
                .renaming_table
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentDetachPartition" => self
                .require_concurrent_detach_partition
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentIndexCreation" => self
                .require_concurrent_index_creation
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentIndexDeletion" => self
                .require_concurrent_index_deletion
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentRefreshMatview" => self
                .require_concurrent_refresh_matview
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireConcurrentReindex" => self
                .require_concurrent_reindex
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireIdleInTransactionTimeout" => self
                .require_idle_in_transaction_timeout
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireSeparateConstraintValidation" => self
                .require_separate_constraint_validation
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "requireStatementTimeout" => self
                .require_statement_timeout
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "runningStatementWhileHoldingAccessExclusive" => self
                .running_statement_while_holding_access_exclusive
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            "transactionNesting" => self
                .transaction_nesting
                .as_ref()
                .and_then(RuleConfiguration::get_options),
            _ => None,
        }
    }
    #[doc = r" The names of all rules configured here."]
    pub fn configured_rules(&self) -> Vec<&'static str> {
        let mut rules = Vec::new();
        if self.add_serial_column.is_some() {
            rules.push("addSerialColumn");
        }
        if self.adding_field_with_default.is_some() {
            rules.push("addingFieldWithDefault");
        }
        if self.adding_foreign_key_constraint.is_some() {
            rules.push("addingForeignKeyConstraint");
        }
        if self.adding_not_null_field.is_some() {
            rules.push("addingNotNullField");
        }
        if self.adding_primary_key_constraint.is_some() {
            rules.push("addingPrimaryKeyConstraint");
        }
        if self.adding_required_field.is_some() {
            rules.push("addingRequiredField");
        }
        if self.avoid_adding_exclusion_constraint.is_some() {
            rules.push("avoidAddingExclusionConstraint");
        }
        if self.avoid_alter_enum_add_value.is_some() {
            rules.push("avoidAlterEnumAddValue");
        }
        if self.avoid_attaching_partition.is_some() {
            rules.push("avoidAttachingPartition");
        }
        if self.avoid_create_trigger.is_some() {
            rules.push("avoidCreateTrigger");
        }
        if self.avoid_enable_disable_trigger.is_some() {
            rules.push("avoidEnableDisableTrigger");
        }
        if self.avoid_wide_lock_window.is_some() {
            rules.push("avoidWideLockWindow");
        }
        if self.ban_char_field.is_some() {
            rules.push("banCharField");
        }
        if self.ban_concurrent_index_creation_in_transaction.is_some() {
            rules.push("banConcurrentIndexCreationInTransaction");
        }
        if self.ban_delete_without_where.is_some() {
            rules.push("banDeleteWithoutWhere");
        }
        if self.ban_drop_column.is_some() {
            rules.push("banDropColumn");
        }
        if self.ban_drop_database.is_some() {
            rules.push("banDropDatabase");
        }
        if self.ban_drop_not_null.is_some() {
            rules.push("banDropNotNull");
        }
        if self.ban_drop_schema.is_some() {
            rules.push("banDropSchema");
        }
        if self.ban_drop_table.is_some() {
            rules.push("banDropTable");
        }
        if self.ban_drop_trigger.is_some() {
            rules.push("banDropTrigger");
        }
        if self.ban_truncate.is_some() {
            rules.push("banTruncate");
        }
        if self.ban_truncate_cascade.is_some() {
            rules.push("banTruncateCascade");
        }
        if self.ban_update_without_where.is_some() {
            rules.push("banUpdateWithoutWhere");
        }
        if self.ban_vacuum_full.is_some() {
            rules.push("banVacuumFull");
        }
        if self.changing_column_type.is_some() {
            rules.push("changingColumnType");
        }
        if self.concurrent_refresh_matview_lock.is_some() {
            rules.push("concurrentRefreshMatviewLock");
        }
        if self.constraint_missing_not_valid.is_some() {
            rules.push("constraintMissingNotValid");
        }
        if self.creating_enum.is_some() {
            rules.push("creatingEnum");
        }
        if self.disallow_unique_constraint.is_some() {
            rules.push("disallowUniqueConstraint");
        }
        if self.lock_timeout_warning.is_some() {
            rules.push("lockTimeoutWarning");
        }
        if self.multiple_alter_table.is_some() {
            rules.push("multipleAlterTable");
        }
        if self.prefer_big_int.is_some() {
            rules.push("preferBigInt");
        }
        if self.prefer_bigint_over_int.is_some() {
            rules.push("preferBigintOverInt");
        }
        if self.prefer_bigint_over_smallint.is_some() {
            rules.push("preferBigintOverSmallint");
        }
        if self.prefer_identity.is_some() {
            rules.push("preferIdentity");
        }
        if self.prefer_jsonb.is_some() {
            rules.push("preferJsonb");
        }
        if self.prefer_robust_stmts.is_some() {
            rules.push("preferRobustStmts");
        }
        if self.prefer_text_field.is_some() {
            rules.push("preferTextField");
        }
        if self.prefer_timestamptz.is_some() {
            rules.push("preferTimestamptz");
        }
        if self.renaming_column.is_some() {
            rules.push("renamingColumn");
        }
        if self.renaming_table.is_some() {
            rules.push("renamingTable");
        }
        if self.require_concurrent_detach_partition.is_some() {
            rules.push("requireConcurrentDetachPartition");
        }
        if self.require_concurrent_index_creation.is_some() {
            rules.push("requireConcurrentIndexCreation");
        }
        if self.require_concurrent_index_deletion.is_some() {
            rules.push("requireConcurrentIndexDeletion");
        }
        if self.require_concurrent_refresh_matview.is_some() {
            rules.push("requireConcurrentRefreshMatview");
        }
        if self.require_concurrent_reindex.is_some() {
            rules.push("requireConcurrentReindex");
        }
        if self.require_idle_in_transaction_timeout.is_some() {
            rules.push("requireIdleInTransactionTimeout");
        }
        if self.require_separate_constraint_validation.is_some() {
            rules.push("requireSeparateConstraintValidation");
        }
        if self.require_statement_timeout.is_some() {
            rules.push("requireStatementTimeout");
        }
        if self
            .running_statement_while_holding_access_exclusive
            .is_some()
        {
            rules.push("runningStatementWhileHoldingAccessExclusive");
        }
        if self.transaction_nesting.is_some() {
            rules.push("transactionNesting");
        }
        rules
    }
}
#[doc = r" The level of all rules of a group, unless a rule is configured individually."]
#[derive(Clone, Debug, Default, Deserialize, Eq, Merge, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "LinterGroups"))]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Groups {
    #[doc = "Code that fails at runtime for reasons other than names or types."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correctness: Option<RulePlainConfiguration>,
    #[doc = "Valid code that may be dangerous against a live database: locks, rewrites, or blocking."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety: Option<RulePlainConfiguration>,
    #[doc = "Code that can be exploited or that depends on an attacker-controlled search path. Not enabled by the recommended preset."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<RulePlainConfiguration>,
    #[doc = "Code that loses data or breaks existing clients."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive: Option<RulePlainConfiguration>,
    #[doc = "Valid code that is slower than it needs to be. Not enabled by the recommended preset."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub performance: Option<RulePlainConfiguration>,
    #[doc = "Schema design preferences. Not enabled by the recommended preset."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<RulePlainConfiguration>,
    #[doc = "Code that fails at runtime because of names or types. Needs a database connection."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typecheck: Option<RulePlainConfiguration>,
    #[doc = "New rules that are still being tested. Never enabled by presets."]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nursery: Option<RulePlainConfiguration>,
}
impl Groups {
    #[doc = r" The level configured for a group, if any."]
    pub fn level(&self, group: &str) -> Option<RulePlainConfiguration> {
        match group {
            "correctness" => self.correctness,
            "safety" => self.safety,
            "security" => self.security,
            "destructive" => self.destructive,
            "performance" => self.performance,
            "style" => self.style,
            "typecheck" => self.typecheck,
            "nursery" => self.nursery,
            _ => None,
        }
    }
}
