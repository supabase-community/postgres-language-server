//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod avoid_alter_enum_add_value;
pub(crate) mod ban_concurrent_index_creation_in_transaction;
pub(crate) mod ban_duplicate_column_assignments;
pub(crate) mod ban_non_transactional_statement_in_transaction;
pub(crate) mod ban_uncommitted_transaction;
pub(crate) mod identifier_too_long;
pub(crate) mod invalid_drop_type_signature;
pub(crate) mod invalid_format_string;
pub(crate) mod no_automatic_variable_assignment;
pub(crate) mod no_copy_client_in_function;
pub(crate) mod no_into_without_returning;
pub(crate) mod no_labeled_expression;
pub(crate) mod no_multi_column_expression;
pub(crate) mod no_query_in_expression;
pub(crate) mod no_reraise_outside_handler;
pub(crate) mod no_stacked_diagnostics_outside_handler;
pub(crate) mod no_transaction_control_in_function;
pub(crate) mod no_unassigned_out_parameters;
pub(crate) mod no_unassigned_record;
pub(crate) mod no_undefined_execute_parameters;
pub(crate) mod no_unreachable_code;
pub(crate) mod no_unread_parameters;
pub(crate) mod no_unread_variables;
pub(crate) mod no_unused_execute_parameters;
pub(crate) mod no_unused_format_arguments;
pub(crate) mod no_unused_parameters;
pub(crate) mod no_unused_variables;
pub(crate) mod no_write_in_stable_function;
pub(crate) mod require_return;
pub(crate) mod require_select_into;
pub(crate) mod transaction_nesting;
declare_lint_group! { pub Correctness { name : "correctness" , rules : [self :: avoid_alter_enum_add_value :: AvoidAlterEnumAddValue , self :: ban_concurrent_index_creation_in_transaction :: BanConcurrentIndexCreationInTransaction , self :: ban_duplicate_column_assignments :: BanDuplicateColumnAssignments , self :: ban_non_transactional_statement_in_transaction :: BanNonTransactionalStatementInTransaction , self :: ban_uncommitted_transaction :: BanUncommittedTransaction , self :: identifier_too_long :: IdentifierTooLong , self :: invalid_drop_type_signature :: InvalidDropTypeSignature , self :: invalid_format_string :: InvalidFormatString , self :: no_automatic_variable_assignment :: NoAutomaticVariableAssignment , self :: no_copy_client_in_function :: NoCopyClientInFunction , self :: no_into_without_returning :: NoIntoWithoutReturning , self :: no_labeled_expression :: NoLabeledExpression , self :: no_multi_column_expression :: NoMultiColumnExpression , self :: no_query_in_expression :: NoQueryInExpression , self :: no_reraise_outside_handler :: NoReraiseOutsideHandler , self :: no_stacked_diagnostics_outside_handler :: NoStackedDiagnosticsOutsideHandler , self :: no_transaction_control_in_function :: NoTransactionControlInFunction , self :: no_unassigned_out_parameters :: NoUnassignedOutParameters , self :: no_unassigned_record :: NoUnassignedRecord , self :: no_undefined_execute_parameters :: NoUndefinedExecuteParameters , self :: no_unreachable_code :: NoUnreachableCode , self :: no_unread_parameters :: NoUnreadParameters , self :: no_unread_variables :: NoUnreadVariables , self :: no_unused_execute_parameters :: NoUnusedExecuteParameters , self :: no_unused_format_arguments :: NoUnusedFormatArguments , self :: no_unused_parameters :: NoUnusedParameters , self :: no_unused_variables :: NoUnusedVariables , self :: no_write_in_stable_function :: NoWriteInStableFunction , self :: require_return :: RequireReturn , self :: require_select_into :: RequireSelectInto , self :: transaction_nesting :: TransactionNesting ,] } }
