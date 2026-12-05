//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod avoid_alter_enum_add_value;
pub(crate) mod ban_concurrent_index_creation_in_transaction;
pub(crate) mod ban_duplicate_column_assignments;
pub(crate) mod ban_non_transactional_statement_in_transaction;
pub(crate) mod ban_uncommitted_transaction;
pub(crate) mod identifier_too_long;
pub(crate) mod invalid_drop_type_signature;
pub(crate) mod no_automatic_variable_assignment;
pub(crate) mod no_unassigned_out_parameters;
pub(crate) mod no_unreachable_code;
pub(crate) mod no_unread_parameters;
pub(crate) mod no_unread_variables;
pub(crate) mod no_unused_parameters;
pub(crate) mod no_unused_variables;
pub(crate) mod transaction_nesting;
declare_lint_group! { pub Correctness { name : "correctness" , rules : [self :: avoid_alter_enum_add_value :: AvoidAlterEnumAddValue , self :: ban_concurrent_index_creation_in_transaction :: BanConcurrentIndexCreationInTransaction , self :: ban_duplicate_column_assignments :: BanDuplicateColumnAssignments , self :: ban_non_transactional_statement_in_transaction :: BanNonTransactionalStatementInTransaction , self :: ban_uncommitted_transaction :: BanUncommittedTransaction , self :: identifier_too_long :: IdentifierTooLong , self :: invalid_drop_type_signature :: InvalidDropTypeSignature , self :: no_automatic_variable_assignment :: NoAutomaticVariableAssignment , self :: no_unassigned_out_parameters :: NoUnassignedOutParameters , self :: no_unreachable_code :: NoUnreachableCode , self :: no_unread_parameters :: NoUnreadParameters , self :: no_unread_variables :: NoUnreadVariables , self :: no_unused_parameters :: NoUnusedParameters , self :: no_unused_variables :: NoUnusedVariables , self :: transaction_nesting :: TransactionNesting ,] } }
