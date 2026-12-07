//! Generated file, do not edit by hand, see `xtask/codegen`

use crate::lint;
pub type AddSerialColumn =
    <lint::safety::add_serial_column::AddSerialColumn as crate::LinterRule>::Options;
pub type AddingFieldWithDefault =
    <lint::safety::adding_field_with_default::AddingFieldWithDefault as crate::LinterRule>::Options;
pub type AddingForeignKeyConstraint = < lint :: safety :: adding_foreign_key_constraint :: AddingForeignKeyConstraint as crate :: LinterRule > :: Options ;
pub type AddingNotNullField =
    <lint::safety::adding_not_null_field::AddingNotNullField as crate::LinterRule>::Options;
pub type AddingPrimaryKeyConstraint = < lint :: safety :: adding_primary_key_constraint :: AddingPrimaryKeyConstraint as crate :: LinterRule > :: Options ;
pub type AddingRequiredField =
    <lint::destructive::adding_required_field::AddingRequiredField as crate::LinterRule>::Options;
pub type AmbiguousColumn =
    <lint::typecheck::ambiguous_column::AmbiguousColumn as crate::LinterRule>::Options;
pub type AssignmentTypeMismatch = < lint :: typecheck :: assignment_type_mismatch :: AssignmentTypeMismatch as crate :: LinterRule > :: Options ;
pub type AvoidAddingExclusionConstraint = < lint :: safety :: avoid_adding_exclusion_constraint :: AvoidAddingExclusionConstraint as crate :: LinterRule > :: Options ;
pub type AvoidAlterEnumAddValue = < lint :: correctness :: avoid_alter_enum_add_value :: AvoidAlterEnumAddValue as crate :: LinterRule > :: Options ;
pub type AvoidAttachingPartition = < lint :: safety :: avoid_attaching_partition :: AvoidAttachingPartition as crate :: LinterRule > :: Options ;
pub type AvoidCreateTrigger =
    <lint::safety::avoid_create_trigger::AvoidCreateTrigger as crate::LinterRule>::Options;
pub type AvoidEnableDisableTrigger = < lint :: safety :: avoid_enable_disable_trigger :: AvoidEnableDisableTrigger as crate :: LinterRule > :: Options ;
pub type AvoidWideLockWindow =
    <lint::safety::avoid_wide_lock_window::AvoidWideLockWindow as crate::LinterRule>::Options;
pub type BanAlterDatabaseOptions = < lint :: destructive :: ban_alter_database_options :: BanAlterDatabaseOptions as crate :: LinterRule > :: Options ;
pub type BanAlterDomainWithAddConstraint = < lint :: safety :: ban_alter_domain_with_add_constraint :: BanAlterDomainWithAddConstraint as crate :: LinterRule > :: Options ;
pub type BanAlterExtension =
    <lint::destructive::ban_alter_extension::BanAlterExtension as crate::LinterRule>::Options;
pub type BanAlterFunctionOptions = < lint :: destructive :: ban_alter_function_options :: BanAlterFunctionOptions as crate :: LinterRule > :: Options ;
pub type BanAlterGeneratedExpression = < lint :: destructive :: ban_alter_generated_expression :: BanAlterGeneratedExpression as crate :: LinterRule > :: Options ;
pub type BanAlterIdentity =
    <lint::destructive::ban_alter_identity::BanAlterIdentity as crate::LinterRule>::Options;
pub type BanAlterPolicyCondition = < lint :: destructive :: ban_alter_policy_condition :: BanAlterPolicyCondition as crate :: LinterRule > :: Options ;
pub type BanAlterPolicyRoles =
    <lint::destructive::ban_alter_policy_roles::BanAlterPolicyRoles as crate::LinterRule>::Options;
pub type BanAlterRoleOptions =
    <lint::destructive::ban_alter_role_options::BanAlterRoleOptions as crate::LinterRule>::Options;
pub type BanAlterRowLevelSecurity = < lint :: destructive :: ban_alter_row_level_security :: BanAlterRowLevelSecurity as crate :: LinterRule > :: Options ;
pub type BanAlterSystemOptions = < lint :: destructive :: ban_alter_system_options :: BanAlterSystemOptions as crate :: LinterRule > :: Options ;
pub type BanAlterViewOptions =
    <lint::destructive::ban_alter_view_options::BanAlterViewOptions as crate::LinterRule>::Options;
pub type BanCharField = <lint::style::ban_char_field::BanCharField as crate::LinterRule>::Options;
pub type BanConcurrentIndexCreationInTransaction = < lint :: correctness :: ban_concurrent_index_creation_in_transaction :: BanConcurrentIndexCreationInTransaction as crate :: LinterRule > :: Options ;
pub type BanCreateDomainWithConstraint = < lint :: safety :: ban_create_domain_with_constraint :: BanCreateDomainWithConstraint as crate :: LinterRule > :: Options ;
pub type BanDeleteWithoutWhere = < lint :: destructive :: ban_delete_without_where :: BanDeleteWithoutWhere as crate :: LinterRule > :: Options ;
pub type BanDropColumn =
    <lint::destructive::ban_drop_column::BanDropColumn as crate::LinterRule>::Options;
pub type BanDropConstraint =
    <lint::destructive::ban_drop_constraint::BanDropConstraint as crate::LinterRule>::Options;
pub type BanDropDatabase =
    <lint::destructive::ban_drop_database::BanDropDatabase as crate::LinterRule>::Options;
pub type BanDropDefault =
    <lint::destructive::ban_drop_default::BanDropDefault as crate::LinterRule>::Options;
pub type BanDropDomain =
    <lint::destructive::ban_drop_domain::BanDropDomain as crate::LinterRule>::Options;
pub type BanDropExtension =
    <lint::destructive::ban_drop_extension::BanDropExtension as crate::LinterRule>::Options;
pub type BanDropFunction =
    <lint::destructive::ban_drop_function::BanDropFunction as crate::LinterRule>::Options;
pub type BanDropGeneratedExpression = < lint :: destructive :: ban_drop_generated_expression :: BanDropGeneratedExpression as crate :: LinterRule > :: Options ;
pub type BanDropNotNull =
    <lint::destructive::ban_drop_not_null::BanDropNotNull as crate::LinterRule>::Options;
pub type BanDropPolicy =
    <lint::destructive::ban_drop_policy::BanDropPolicy as crate::LinterRule>::Options;
pub type BanDropSchema =
    <lint::destructive::ban_drop_schema::BanDropSchema as crate::LinterRule>::Options;
pub type BanDropSequence =
    <lint::destructive::ban_drop_sequence::BanDropSequence as crate::LinterRule>::Options;
pub type BanDropTable =
    <lint::destructive::ban_drop_table::BanDropTable as crate::LinterRule>::Options;
pub type BanDropTrigger =
    <lint::safety::ban_drop_trigger::BanDropTrigger as crate::LinterRule>::Options;
pub type BanDropType =
    <lint::destructive::ban_drop_type::BanDropType as crate::LinterRule>::Options;
pub type BanDropView =
    <lint::destructive::ban_drop_view::BanDropView as crate::LinterRule>::Options;
pub type BanDuplicateColumnAssignments = < lint :: correctness :: ban_duplicate_column_assignments :: BanDuplicateColumnAssignments as crate :: LinterRule > :: Options ;
pub type BanNonTransactionalStatementInTransaction = < lint :: correctness :: ban_non_transactional_statement_in_transaction :: BanNonTransactionalStatementInTransaction as crate :: LinterRule > :: Options ;
pub type BanReplaceViewFunction = < lint :: destructive :: ban_replace_view_function :: BanReplaceViewFunction as crate :: LinterRule > :: Options ;
pub type BanReplicaIdentity =
    <lint::destructive::ban_replica_identity::BanReplicaIdentity as crate::LinterRule>::Options;
pub type BanSetSchema =
    <lint::destructive::ban_set_schema::BanSetSchema as crate::LinterRule>::Options;
pub type BanTruncate = <lint::destructive::ban_truncate::BanTruncate as crate::LinterRule>::Options;
pub type BanTruncateCascade =
    <lint::destructive::ban_truncate_cascade::BanTruncateCascade as crate::LinterRule>::Options;
pub type BanUncommittedTransaction = < lint :: correctness :: ban_uncommitted_transaction :: BanUncommittedTransaction as crate :: LinterRule > :: Options ;
pub type BanUpdateWithoutWhere = < lint :: destructive :: ban_update_without_where :: BanUpdateWithoutWhere as crate :: LinterRule > :: Options ;
pub type BanVacuumFull =
    <lint::safety::ban_vacuum_full::BanVacuumFull as crate::LinterRule>::Options;
pub type ChangingColumnType =
    <lint::destructive::changing_column_type::ChangingColumnType as crate::LinterRule>::Options;
pub type ConstraintMissingNotValid = < lint :: safety :: constraint_missing_not_valid :: ConstraintMissingNotValid as crate :: LinterRule > :: Options ;
pub type CreatingEnum = <lint::style::creating_enum::CreatingEnum as crate::LinterRule>::Options;
pub type DisallowUniqueConstraint = < lint :: safety :: disallow_unique_constraint :: DisallowUniqueConstraint as crate :: LinterRule > :: Options ;
pub type FunctionArgumentMismatch = < lint :: typecheck :: function_argument_mismatch :: FunctionArgumentMismatch as crate :: LinterRule > :: Options ;
pub type FunctionReturnTypeMismatch = < lint :: typecheck :: function_return_type_mismatch :: FunctionReturnTypeMismatch as crate :: LinterRule > :: Options ;
pub type GeneratedColumnAssignment = < lint :: typecheck :: generated_column_assignment :: GeneratedColumnAssignment as crate :: LinterRule > :: Options ;
pub type IdentifierTooLong =
    <lint::correctness::identifier_too_long::IdentifierTooLong as crate::LinterRule>::Options;
pub type InsertColumnMismatch =
    <lint::typecheck::insert_column_mismatch::InsertColumnMismatch as crate::LinterRule>::Options;
pub type IntoTargetMismatch =
    <lint::typecheck::into_target_mismatch::IntoTargetMismatch as crate::LinterRule>::Options;
pub type InvalidCallArgument =
    <lint::typecheck::invalid_call_argument::InvalidCallArgument as crate::LinterRule>::Options;
pub type InvalidCast = <lint::typecheck::invalid_cast::InvalidCast as crate::LinterRule>::Options;
pub type InvalidDropTypeSignature = < lint :: correctness :: invalid_drop_type_signature :: InvalidDropTypeSignature as crate :: LinterRule > :: Options ;
pub type InvalidFormatString =
    <lint::correctness::invalid_format_string::InvalidFormatString as crate::LinterRule>::Options;
pub type InvalidMerge =
    <lint::typecheck::invalid_merge::InvalidMerge as crate::LinterRule>::Options;
pub type InvalidSelectInto =
    <lint::typecheck::invalid_select_into::InvalidSelectInto as crate::LinterRule>::Options;
pub type InvalidSequenceReference = < lint :: typecheck :: invalid_sequence_reference :: InvalidSequenceReference as crate :: LinterRule > :: Options ;
pub type LockTimeoutWarning =
    <lint::safety::lock_timeout_warning::LockTimeoutWarning as crate::LinterRule>::Options;
pub type MissingFromClauseEntry = < lint :: typecheck :: missing_from_clause_entry :: MissingFromClauseEntry as crate :: LinterRule > :: Options ;
pub type MultipleAlterTable =
    <lint::safety::multiple_alter_table::MultipleAlterTable as crate::LinterRule>::Options;
pub type NoAutomaticVariableAssignment = < lint :: correctness :: no_automatic_variable_assignment :: NoAutomaticVariableAssignment as crate :: LinterRule > :: Options ;
pub type NoCompositeOutParameter = < lint :: performance :: no_composite_out_parameter :: NoCompositeOutParameter as crate :: LinterRule > :: Options ;
pub type NoConstantAssignment =
    <lint::typecheck::no_constant_assignment::NoConstantAssignment as crate::LinterRule>::Options;
pub type NoConstantExecute =
    <lint::performance::no_constant_execute::NoConstantExecute as crate::LinterRule>::Options;
pub type NoCopyClientInFunction = < lint :: correctness :: no_copy_client_in_function :: NoCopyClientInFunction as crate :: LinterRule > :: Options ;
pub type NoImplicitAssignmentCast = < lint :: performance :: no_implicit_assignment_cast :: NoImplicitAssignmentCast as crate :: LinterRule > :: Options ;
pub type NoIntoWithoutReturning = < lint :: correctness :: no_into_without_returning :: NoIntoWithoutReturning as crate :: LinterRule > :: Options ;
pub type NoLabeledExpression =
    <lint::correctness::no_labeled_expression::NoLabeledExpression as crate::LinterRule>::Options;
pub type NoMultiColumnExpression = < lint :: correctness :: no_multi_column_expression :: NoMultiColumnExpression as crate :: LinterRule > :: Options ;
pub type NoQueryInExpression =
    <lint::correctness::no_query_in_expression::NoQueryInExpression as crate::LinterRule>::Options;
pub type NoRefcursorName =
    <lint::style::no_refcursor_name::NoRefcursorName as crate::LinterRule>::Options;
pub type NoReraiseOutsideHandler = < lint :: correctness :: no_reraise_outside_handler :: NoReraiseOutsideHandler as crate :: LinterRule > :: Options ;
pub type NoReservedKeywordNames =
    <lint::style::no_reserved_keyword_names::NoReservedKeywordNames as crate::LinterRule>::Options;
pub type NoShadowedParameters =
    <lint::style::no_shadowed_parameters::NoShadowedParameters as crate::LinterRule>::Options;
pub type NoShadowedVariables =
    <lint::style::no_shadowed_variables::NoShadowedVariables as crate::LinterRule>::Options;
pub type NoStackedDiagnosticsOutsideHandler = < lint :: correctness :: no_stacked_diagnostics_outside_handler :: NoStackedDiagnosticsOutsideHandler as crate :: LinterRule > :: Options ;
pub type NoTransactionControlInFunction = < lint :: correctness :: no_transaction_control_in_function :: NoTransactionControlInFunction as crate :: LinterRule > :: Options ;
pub type NoUnassignedOutParameters = < lint :: correctness :: no_unassigned_out_parameters :: NoUnassignedOutParameters as crate :: LinterRule > :: Options ;
pub type NoUnassignedRecord =
    <lint::correctness::no_unassigned_record::NoUnassignedRecord as crate::LinterRule>::Options;
pub type NoUndefinedExecuteParameters = < lint :: correctness :: no_undefined_execute_parameters :: NoUndefinedExecuteParameters as crate :: LinterRule > :: Options ;
pub type NoUnreachableCode =
    <lint::correctness::no_unreachable_code::NoUnreachableCode as crate::LinterRule>::Options;
pub type NoUnreadParameters =
    <lint::correctness::no_unread_parameters::NoUnreadParameters as crate::LinterRule>::Options;
pub type NoUnreadVariables =
    <lint::correctness::no_unread_variables::NoUnreadVariables as crate::LinterRule>::Options;
pub type NoUnsafeDynamicSql =
    <lint::security::no_unsafe_dynamic_sql::NoUnsafeDynamicSql as crate::LinterRule>::Options;
pub type NoUnusedExecuteParameters = < lint :: correctness :: no_unused_execute_parameters :: NoUnusedExecuteParameters as crate :: LinterRule > :: Options ;
pub type NoUnusedFormatArguments = < lint :: correctness :: no_unused_format_arguments :: NoUnusedFormatArguments as crate :: LinterRule > :: Options ;
pub type NoUnusedParameters =
    <lint::correctness::no_unused_parameters::NoUnusedParameters as crate::LinterRule>::Options;
pub type NoUnusedVariables =
    <lint::correctness::no_unused_variables::NoUnusedVariables as crate::LinterRule>::Options;
pub type NoWriteInStableFunction = < lint :: correctness :: no_write_in_stable_function :: NoWriteInStableFunction as crate :: LinterRule > :: Options ;
pub type OperatorTypeMismatch =
    <lint::typecheck::operator_type_mismatch::OperatorTypeMismatch as crate::LinterRule>::Options;
pub type PlpgsqlReturnTypeMismatch = < lint :: typecheck :: plpgsql_return_type_mismatch :: PlpgsqlReturnTypeMismatch as crate :: LinterRule > :: Options ;
pub type PlpgsqlTypeMismatch =
    <lint::typecheck::plpgsql_type_mismatch::PlpgsqlTypeMismatch as crate::LinterRule>::Options;
pub type PreferAssignment =
    <lint::performance::prefer_assignment::PreferAssignment as crate::LinterRule>::Options;
pub type PreferBigInt = <lint::style::prefer_big_int::PreferBigInt as crate::LinterRule>::Options;
pub type PreferIdentity =
    <lint::style::prefer_identity::PreferIdentity as crate::LinterRule>::Options;
pub type PreferJsonb = <lint::style::prefer_jsonb::PreferJsonb as crate::LinterRule>::Options;
pub type PreferLowerVolatility = < lint :: performance :: prefer_lower_volatility :: PreferLowerVolatility as crate :: LinterRule > :: Options ;
pub type PreferRobustStmts =
    <lint::safety::prefer_robust_stmts::PreferRobustStmts as crate::LinterRule>::Options;
pub type PreferTextField =
    <lint::style::prefer_text_field::PreferTextField as crate::LinterRule>::Options;
pub type PreferTimestamptz =
    <lint::style::prefer_timestamptz::PreferTimestamptz as crate::LinterRule>::Options;
pub type RenamingColumn =
    <lint::destructive::renaming_column::RenamingColumn as crate::LinterRule>::Options;
pub type RenamingObject =
    <lint::destructive::renaming_object::RenamingObject as crate::LinterRule>::Options;
pub type RenamingTable =
    <lint::destructive::renaming_table::RenamingTable as crate::LinterRule>::Options;
pub type RequireColumnQualifier =
    <lint::style::require_column_qualifier::RequireColumnQualifier as crate::LinterRule>::Options;
pub type RequireConcurrentDetachPartition = < lint :: safety :: require_concurrent_detach_partition :: RequireConcurrentDetachPartition as crate :: LinterRule > :: Options ;
pub type RequireConcurrentIndexCreation = < lint :: safety :: require_concurrent_index_creation :: RequireConcurrentIndexCreation as crate :: LinterRule > :: Options ;
pub type RequireConcurrentIndexDeletion = < lint :: safety :: require_concurrent_index_deletion :: RequireConcurrentIndexDeletion as crate :: LinterRule > :: Options ;
pub type RequireConcurrentRefreshMatview = < lint :: safety :: require_concurrent_refresh_matview :: RequireConcurrentRefreshMatview as crate :: LinterRule > :: Options ;
pub type RequireConcurrentReindex = < lint :: safety :: require_concurrent_reindex :: RequireConcurrentReindex as crate :: LinterRule > :: Options ;
pub type RequireEnumValueOrdering = < lint :: style :: require_enum_value_ordering :: RequireEnumValueOrdering as crate :: LinterRule > :: Options ;
pub type RequireFunctionSchema =
    <lint::style::require_function_schema::RequireFunctionSchema as crate::LinterRule>::Options;
pub type RequireFunctionSearchPath = < lint :: security :: require_function_search_path :: RequireFunctionSearchPath as crate :: LinterRule > :: Options ;
pub type RequireIdleInTransactionTimeout = < lint :: safety :: require_idle_in_transaction_timeout :: RequireIdleInTransactionTimeout as crate :: LinterRule > :: Options ;
pub type RequireOperatorSchema =
    <lint::style::require_operator_schema::RequireOperatorSchema as crate::LinterRule>::Options;
pub type RequireRelationSchema =
    <lint::style::require_relation_schema::RequireRelationSchema as crate::LinterRule>::Options;
pub type RequireReturn =
    <lint::correctness::require_return::RequireReturn as crate::LinterRule>::Options;
pub type RequireSelectInto =
    <lint::correctness::require_select_into::RequireSelectInto as crate::LinterRule>::Options;
pub type RequireSeparateConstraintValidation = < lint :: safety :: require_separate_constraint_validation :: RequireSeparateConstraintValidation as crate :: LinterRule > :: Options ;
pub type RequireStatementTimeout = < lint :: safety :: require_statement_timeout :: RequireStatementTimeout as crate :: LinterRule > :: Options ;
pub type RequireTableSchema =
    <lint::style::require_table_schema::RequireTableSchema as crate::LinterRule>::Options;
pub type RequireTypeSchema =
    <lint::style::require_type_schema::RequireTypeSchema as crate::LinterRule>::Options;
pub type RunningStatementWhileHoldingAccessExclusive = < lint :: safety :: running_statement_while_holding_access_exclusive :: RunningStatementWhileHoldingAccessExclusive as crate :: LinterRule > :: Options ;
pub type TransactionNesting =
    <lint::correctness::transaction_nesting::TransactionNesting as crate::LinterRule>::Options;
pub type UnknownColumn =
    <lint::typecheck::unknown_column::UnknownColumn as crate::LinterRule>::Options;
pub type UnknownFunction =
    <lint::typecheck::unknown_function::UnknownFunction as crate::LinterRule>::Options;
pub type UnknownRelation =
    <lint::typecheck::unknown_relation::UnknownRelation as crate::LinterRule>::Options;
pub type UnknownSchema =
    <lint::typecheck::unknown_schema::UnknownSchema as crate::LinterRule>::Options;
pub type UnknownType = <lint::typecheck::unknown_type::UnknownType as crate::LinterRule>::Options;
pub type VolatilityMismatch =
    <lint::typecheck::volatility_mismatch::VolatilityMismatch as crate::LinterRule>::Options;
