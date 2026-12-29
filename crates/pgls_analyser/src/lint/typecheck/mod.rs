//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod ambiguous_column;
pub(crate) mod assignment_type_mismatch;
pub(crate) mod function_argument_mismatch;
pub(crate) mod function_return_type_mismatch;
pub(crate) mod generated_column_assignment;
pub(crate) mod insert_column_mismatch;
pub(crate) mod into_target_mismatch;
pub(crate) mod invalid_call_argument;
pub(crate) mod invalid_cast;
pub(crate) mod invalid_merge;
pub(crate) mod invalid_select_into;
pub(crate) mod invalid_sequence_reference;
pub(crate) mod missing_from_clause_entry;
pub(crate) mod no_constant_assignment;
pub(crate) mod operator_type_mismatch;
pub(crate) mod plpgsql_return_type_mismatch;
pub(crate) mod plpgsql_type_mismatch;
pub(crate) mod unknown_column;
pub(crate) mod unknown_function;
pub(crate) mod unknown_relation;
pub(crate) mod unknown_schema;
pub(crate) mod unknown_type;
pub(crate) mod volatility_mismatch;
declare_lint_group! { pub Typecheck { name : "typecheck" , rules : [self :: ambiguous_column :: AmbiguousColumn , self :: assignment_type_mismatch :: AssignmentTypeMismatch , self :: function_argument_mismatch :: FunctionArgumentMismatch , self :: function_return_type_mismatch :: FunctionReturnTypeMismatch , self :: generated_column_assignment :: GeneratedColumnAssignment , self :: insert_column_mismatch :: InsertColumnMismatch , self :: into_target_mismatch :: IntoTargetMismatch , self :: invalid_call_argument :: InvalidCallArgument , self :: invalid_cast :: InvalidCast , self :: invalid_merge :: InvalidMerge , self :: invalid_select_into :: InvalidSelectInto , self :: invalid_sequence_reference :: InvalidSequenceReference , self :: missing_from_clause_entry :: MissingFromClauseEntry , self :: no_constant_assignment :: NoConstantAssignment , self :: operator_type_mismatch :: OperatorTypeMismatch , self :: plpgsql_return_type_mismatch :: PlpgsqlReturnTypeMismatch , self :: plpgsql_type_mismatch :: PlpgsqlTypeMismatch , self :: unknown_column :: UnknownColumn , self :: unknown_function :: UnknownFunction , self :: unknown_relation :: UnknownRelation , self :: unknown_schema :: UnknownSchema , self :: unknown_type :: UnknownType , self :: volatility_mismatch :: VolatilityMismatch ,] } }
