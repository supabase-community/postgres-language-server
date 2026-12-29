# Rules

The rules of the Postgres Language Server, by group.

- ✅ The rule is part of the recommended preset.
- 🛠 The rule only runs on files inside the configured `migrations.migrationsDir`.
- 🔧 The rule can fix the issues it reports. Its page says whether the fix is safe.
- 🔌 The rule needs a database connection.

The Source column names the rule of another linter that a rule is ported from or inspired by. See [Related work](<#related-work>).

## Correctness

Code that fails at runtime for reasons other than names or types.

| Rule | Description | Source |
| --- | --- | --- |
| [avoidAlterEnumAddValue](<https://pg-language-server.com/main/reference/rules/avoid-alter-enum-add-value/index.md>) | `ALTER TYPE ... ADD VALUE` cannot run inside a transaction block in older Postgres versions. | [pgfence/alter-enum-add-value](<https://github.com/flvmnt/pgfence>) |
| [banConcurrentIndexCreationInTransaction](<https://pg-language-server.com/main/reference/rules/ban-concurrent-index-creation-in-transaction/index.md>) ✅ | Concurrent index operations are not allowed within a transaction. | [squawk/ban-concurrent-index-creation-in-transaction](<https://squawkhq.com/docs/ban-concurrent-index-creation-in-transaction>) |
| [banDuplicateColumnAssignments](<https://pg-language-server.com/main/reference/rules/ban-duplicate-column-assignments/index.md>) ✅ 🔧 | A column is assigned or declared more than once. | [squawk/ban-duplicate-column-assignments](<https://squawkhq.com/docs/ban-duplicate-column-assignments>) |
| [banNonTransactionalStatementInTransaction](<https://pg-language-server.com/main/reference/rules/ban-non-transactional-statement-in-transaction/index.md>) ✅ | Statements that Postgres can't run inside a transaction block. |  |
| [banUncommittedTransaction](<https://pg-language-server.com/main/reference/rules/ban-uncommitted-transaction/index.md>) ✅ 🛠 🔧 | A transaction is started but never committed or rolled back. | [squawk/ban-uncommitted-transaction](<https://squawkhq.com/docs/ban-uncommitted-transaction>) |
| [identifierTooLong](<https://pg-language-server.com/main/reference/rules/identifier-too-long/index.md>) ✅ 🔧 | Identifiers longer than 63 bytes are silently truncated. | [squawk/identifier-too-long](<https://squawkhq.com/docs/identifier-too-long>) |
| [invalidDropTypeSignature](<https://pg-language-server.com/main/reference/rules/invalid-drop-type-signature/index.md>) ✅ | `DROP TYPE` and `DROP DOMAIN` don't take a parameter list. |  |
| [invalidFormatString](<https://pg-language-server.com/main/reference/rules/invalid-format-string/index.md>) ✅ | A `format()` call whose format string Postgres rejects. | [plpgsql\_check/format-too-few-args](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/format-unterminated](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/format-bad-specifier](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/format-arg-zero](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/format-width-dollar](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/format-out-of-range](<https://github.com/okbob/plpgsql_check>) |
| [noAutomaticVariableAssignment](<https://pg-language-server.com/main/reference/rules/no-automatic-variable-assignment/index.md>) | Assignments to the variables that PL/pgSQL sets itself: the variable of an integer `FOR` loop, `FOUND` and the `TG_` variables. | [plpgsql\_check/modified-auto-variable](<https://github.com/okbob/plpgsql_check>) |
| [noCopyClientInFunction](<https://pg-language-server.com/main/reference/rules/no-copy-client-in-function/index.md>) ✅ | `COPY FROM STDIN` or `COPY TO STDOUT` in PL/pgSQL. | [plpgsql\_check/copy-client](<https://github.com/okbob/plpgsql_check>) |
| [noIntoWithoutReturning](<https://pg-language-server.com/main/reference/rules/no-into-without-returning/index.md>) ✅ | `INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`, `RETURN QUERY` or a cursor over a statement that returns no rows, or `EXECUTE` of a `SELECT INTO`. | [plpgsql\_check/into-without-data](<https://github.com/okbob/plpgsql_check>) |
| [noLabeledExpression](<https://pg-language-server.com/main/reference/rules/no-labeled-expression/index.md>) ✅ | An expression of a PL/pgSQL function or `DO` block that ends in a word Postgres reads as a label. | [plpgsql\_check/expression-label](<https://github.com/okbob/plpgsql_check>) |
| [noMultiColumnExpression](<https://pg-language-server.com/main/reference/rules/no-multi-column-expression/index.md>) ✅ | An expression of a PL/pgSQL function or `DO` block that returns several columns, like `x := 1, 2`. | [plpgsql\_check/expr-column-count](<https://github.com/okbob/plpgsql_check>) |
| [noQueryInExpression](<https://pg-language-server.com/main/reference/rules/no-query-in-expression/index.md>) | An expression of a PL/pgSQL function or `DO` block that is a query, like `x := a from t`. | [plpgsql\_check/impure-expression](<https://github.com/okbob/plpgsql_check>) |
| [noReraiseOutsideHandler](<https://pg-language-server.com/main/reference/rules/no-reraise-outside-handler/index.md>) ✅ | `RAISE` without parameters outside an exception handler. | [plpgsql\_check/raise-outside-handler](<https://github.com/okbob/plpgsql_check>) |
| [noStackedDiagnosticsOutsideHandler](<https://pg-language-server.com/main/reference/rules/no-stacked-diagnostics-outside-handler/index.md>) ✅ | `GET STACKED DIAGNOSTICS` outside an exception handler. | [plpgsql\_check/getdiag-outside-handler](<https://github.com/okbob/plpgsql_check>) |
| [noTransactionControlInFunction](<https://pg-language-server.com/main/reference/rules/no-transaction-control-in-function/index.md>) ✅ | Transaction control that PL/pgSQL rejects when it runs. | [plpgsql\_check/commit-in-function](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/commit-in-subtransaction](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/sql-transaction-stmt](<https://github.com/okbob/plpgsql_check>) |
| [noUnassignedOutParameters](<https://pg-language-server.com/main/reference/rules/no-unassigned-out-parameters/index.md>) ✅ | `OUT` parameters of a PL/pgSQL function or procedure that its body never assigns. | [plpgsql\_check/unmodified-out](<https://github.com/okbob/plpgsql_check>) |
| [noUnassignedRecord](<https://pg-language-server.com/main/reference/rules/no-unassigned-record/index.md>) ✅ | A `record` variable of a PL/pgSQL function or `DO` block whose fields are used before it is assigned. | [plpgsql\_check/record-not-assigned](<https://github.com/okbob/plpgsql_check>) |
| [noUndefinedExecuteParameters](<https://pg-language-server.com/main/reference/rules/no-undefined-execute-parameters/index.md>) ✅ | A `$n` in the SQL of a PL/pgSQL `EXECUTE` that its `USING` clause passes no value for. | [plpgsql\_check/execute-missing-param](<https://github.com/okbob/plpgsql_check>) |
| [noUnreachableCode](<https://pg-language-server.com/main/reference/rules/no-unreachable-code/index.md>) ✅ | Statements that control can never reach in a PL/pgSQL function or `DO` block. | [plpgsql\_check/unreachable-code](<https://github.com/okbob/plpgsql_check>) |
| [noUnreadParameters](<https://pg-language-server.com/main/reference/rules/no-unread-parameters/index.md>) | Parameters of a PL/pgSQL function or procedure that its body assigns but never reads. | [plpgsql\_check/never-read-parameter](<https://github.com/okbob/plpgsql_check>) |
| [noUnreadVariables](<https://pg-language-server.com/main/reference/rules/no-unread-variables/index.md>) ✅ | Variables of a PL/pgSQL function or `DO` block that are assigned but never read. | [plpgsql\_check/never-read-variable](<https://github.com/okbob/plpgsql_check>) |
| [noUnusedExecuteParameters](<https://pg-language-server.com/main/reference/rules/no-unused-execute-parameters/index.md>) | A value of the `USING` clause of a PL/pgSQL `EXECUTE` that its SQL never reads. | [plpgsql\_check/execute-unused-using](<https://github.com/okbob/plpgsql_check>) |
| [noUnusedFormatArguments](<https://pg-language-server.com/main/reference/rules/no-unused-format-arguments/index.md>) | A `format()` call passes an argument that its format string never reads. | [plpgsql\_check/format-unused-args](<https://github.com/okbob/plpgsql_check>) |
| [noUnusedParameters](<https://pg-language-server.com/main/reference/rules/no-unused-parameters/index.md>) ✅ | Parameters of a PL/pgSQL function or procedure that its body never uses. | [plpgsql\_check/unused-parameter](<https://github.com/okbob/plpgsql_check>) |
| [noUnusedVariables](<https://pg-language-server.com/main/reference/rules/no-unused-variables/index.md>) ✅ | Variables that a PL/pgSQL function or `DO` block declares but never uses. | [plpgsql\_check/unused-variable](<https://github.com/okbob/plpgsql_check>) |
| [noWriteInStableFunction](<https://pg-language-server.com/main/reference/rules/no-write-in-stable-function/index.md>) ✅ | A statement that writes in a `STABLE` or `IMMUTABLE` PL/pgSQL function. | [plpgsql\_check/write-in-readonly](<https://github.com/okbob/plpgsql_check>) |
| [requireReturn](<https://pg-language-server.com/main/reference/rules/require-return/index.md>) ✅ | PL/pgSQL functions whose control reaches the end of the body without a `RETURN`. | [plpgsql\_check/missing-return](<https://github.com/okbob/plpgsql_check>) |
| [requireSelectInto](<https://pg-language-server.com/main/reference/rules/require-select-into/index.md>) ✅ | A query in PL/pgSQL whose rows go nowhere. | [plpgsql\_check/no-destination](<https://github.com/okbob/plpgsql_check>) |
| [transactionNesting](<https://pg-language-server.com/main/reference/rules/transaction-nesting/index.md>) | Detects problematic transaction nesting that could lead to unexpected behavior. | [squawk/transaction-nesting](<https://squawkhq.com/docs/transaction-nesting>) |

## Destructive

Code that loses data or breaks existing clients.

| Rule | Description | Source |
| --- | --- | --- |
| [addingRequiredField](<https://pg-language-server.com/main/reference/rules/adding-required-field/index.md>) 🛠 | Adding a new column that is NOT NULL and has no default value to an existing table effectively makes it required. | [squawk/adding-required-field](<https://squawkhq.com/docs/adding-required-field>) |
| [banAlterDatabaseOptions](<https://pg-language-server.com/main/reference/rules/ban-alter-database-options/index.md>) 🛠 | Changing the options or settings of a database may change behaviour for existing clients. | [squawk/ban-alter-database-options](<https://squawkhq.com/docs/ban-alter-database-options>) |
| [banAlterExtension](<https://pg-language-server.com/main/reference/rules/ban-alter-extension/index.md>) 🛠 | Updating an extension or removing an object from it may break existing clients. | [squawk/ban-alter-extension](<https://squawkhq.com/docs/ban-alter-extension>) |
| [banAlterFunctionOptions](<https://pg-language-server.com/main/reference/rules/ban-alter-function-options/index.md>) 🛠 | Changing the options of a function, procedure or routine may change behaviour for existing clients. | [squawk/ban-alter-function-options](<https://squawkhq.com/docs/ban-alter-function-options>) |
| [banAlterGeneratedExpression](<https://pg-language-server.com/main/reference/rules/ban-alter-generated-expression/index.md>) 🛠 | Adding a generated column or changing its expression may break existing clients. | [squawk/ban-alter-generated-expression](<https://squawkhq.com/docs/ban-alter-generated-expression>) |
| [banAlterIdentity](<https://pg-language-server.com/main/reference/rules/ban-alter-identity/index.md>) 🛠 | Changing the identity of a column may break inserts from existing clients. | [squawk/ban-alter-identity](<https://squawkhq.com/docs/ban-alter-identity>) |
| [banAlterPolicyCondition](<https://pg-language-server.com/main/reference/rules/ban-alter-policy-condition/index.md>) 🛠 | Changing the condition of a policy may change access for existing clients. | [squawk/ban-alter-policy-condition](<https://squawkhq.com/docs/ban-alter-policy-condition>) |
| [banAlterPolicyRoles](<https://pg-language-server.com/main/reference/rules/ban-alter-policy-roles/index.md>) 🛠 | Changing the roles of a policy may change access for existing clients. | [squawk/ban-alter-policy-roles](<https://squawkhq.com/docs/ban-alter-policy-roles>) |
| [banAlterRoleOptions](<https://pg-language-server.com/main/reference/rules/ban-alter-role-options/index.md>) 🛠 | Changing the options or settings of a role may change access or behaviour for existing clients. | [squawk/ban-alter-role-options](<https://squawkhq.com/docs/ban-alter-role-options>) |
| [banAlterRowLevelSecurity](<https://pg-language-server.com/main/reference/rules/ban-alter-row-level-security/index.md>) 🛠 | Changing row level security on a table may change access for existing clients. | [squawk/ban-alter-row-level-security](<https://squawkhq.com/docs/ban-alter-row-level-security>) |
| [banAlterSystemOptions](<https://pg-language-server.com/main/reference/rules/ban-alter-system-options/index.md>) 🛠 | Changing the server configuration may change behaviour for existing clients. | [squawk/ban-alter-system-options](<https://squawkhq.com/docs/ban-alter-system-options>) |
| [banAlterViewOptions](<https://pg-language-server.com/main/reference/rules/ban-alter-view-options/index.md>) 🛠 | Changing the options of a view may change behaviour for existing clients. | [squawk/ban-alter-view-options](<https://squawkhq.com/docs/ban-alter-view-options>) |
| [banDeleteWithoutWhere](<https://pg-language-server.com/main/reference/rules/ban-delete-without-where/index.md>) ✅ | A `DELETE` statement without a `WHERE` clause will remove all rows from the table. | [pgfence/delete-without-where](<https://github.com/flvmnt/pgfence>) |
| [banDropColumn](<https://pg-language-server.com/main/reference/rules/ban-drop-column/index.md>) ✅ 🛠 | Dropping a column may break existing clients. | [squawk/ban-drop-column](<https://squawkhq.com/docs/ban-drop-column>) |
| [banDropConstraint](<https://pg-language-server.com/main/reference/rules/ban-drop-constraint/index.md>) 🛠 | Dropping a constraint may break existing clients. | [squawk/ban-drop-constraint](<https://squawkhq.com/docs/ban-drop-constraint>) |
| [banDropDatabase](<https://pg-language-server.com/main/reference/rules/ban-drop-database/index.md>) 🛠 | Dropping a database may break existing clients (and everything else, really). | [squawk/ban-drop-database](<https://squawkhq.com/docs/ban-drop-database>) |
| [banDropDefault](<https://pg-language-server.com/main/reference/rules/ban-drop-default/index.md>) 🛠 | Dropping a column or domain default may break existing clients. | [squawk/ban-drop-default](<https://squawkhq.com/docs/ban-drop-default>) |
| [banDropDomain](<https://pg-language-server.com/main/reference/rules/ban-drop-domain/index.md>) 🛠 | Dropping a domain may break existing clients. | [squawk/ban-drop-domain](<https://squawkhq.com/docs/ban-drop-domain>) |
| [banDropExtension](<https://pg-language-server.com/main/reference/rules/ban-drop-extension/index.md>) 🛠 | Dropping an extension may break existing clients. | [squawk/ban-drop-extension](<https://squawkhq.com/docs/ban-drop-extension>) |
| [banDropFunction](<https://pg-language-server.com/main/reference/rules/ban-drop-function/index.md>) 🛠 | Dropping a function, procedure, routine, or aggregate may break existing clients. | [squawk/ban-drop-function](<https://squawkhq.com/docs/ban-drop-function>) |
| [banDropGeneratedExpression](<https://pg-language-server.com/main/reference/rules/ban-drop-generated-expression/index.md>) 🛠 | Dropping the expression of a generated column may break existing clients. | [squawk/ban-drop-generated-expression](<https://squawkhq.com/docs/ban-drop-generated-expression>) |
| [banDropNotNull](<https://pg-language-server.com/main/reference/rules/ban-drop-not-null/index.md>) ✅ 🛠 | Dropping a NOT NULL constraint may break existing clients. | [squawk/ban-drop-not-null](<https://squawkhq.com/docs/ban-drop-not-null>) |
| [banDropPolicy](<https://pg-language-server.com/main/reference/rules/ban-drop-policy/index.md>) 🛠 | Dropping a policy or rule may change behaviour for existing clients. | [squawk/ban-drop-policy](<https://squawkhq.com/docs/ban-drop-policy>) |
| [banDropSchema](<https://pg-language-server.com/main/reference/rules/ban-drop-schema/index.md>) ✅ 🛠 | Dropping a schema may break existing clients, and with `CASCADE` removes all objects in it. | [pgfence/drop-schema](<https://github.com/flvmnt/pgfence>) |
| [banDropSequence](<https://pg-language-server.com/main/reference/rules/ban-drop-sequence/index.md>) 🛠 | Dropping a sequence may break existing clients. | [squawk/ban-drop-sequence](<https://squawkhq.com/docs/ban-drop-sequence>) |
| [banDropTable](<https://pg-language-server.com/main/reference/rules/ban-drop-table/index.md>) ✅ 🛠 | Dropping a table may break existing clients. | [squawk/ban-drop-table](<https://squawkhq.com/docs/ban-drop-table>) |
| [banDropType](<https://pg-language-server.com/main/reference/rules/ban-drop-type/index.md>) 🛠 | Dropping a type, cast, operator, operator class, or operator family may break existing clients. | [squawk/ban-drop-type](<https://squawkhq.com/docs/ban-drop-type>) |
| [banDropView](<https://pg-language-server.com/main/reference/rules/ban-drop-view/index.md>) 🛠 | Dropping a view or materialized view may break existing clients. | [squawk/ban-drop-view](<https://squawkhq.com/docs/ban-drop-view>) |
| [banReplaceViewFunction](<https://pg-language-server.com/main/reference/rules/ban-replace-view-function/index.md>) 🛠 | Replacing a view, function, procedure, trigger, rule or aggregate may change behaviour for existing clients. | [squawk/ban-replace-view-function](<https://squawkhq.com/docs/ban-replace-view-function>) |
| [banReplicaIdentity](<https://pg-language-server.com/main/reference/rules/ban-replica-identity/index.md>) 🛠 | Changing the replica identity of a table or a publication may break logical replication consumers. | [squawk/ban-replica-identity](<https://squawkhq.com/docs/ban-replica-identity>) |
| [banSetSchema](<https://pg-language-server.com/main/reference/rules/ban-set-schema/index.md>) 🛠 | Moving an object to another schema may break existing clients. | [squawk/ban-set-schema](<https://squawkhq.com/docs/ban-set-schema>) |
| [banTruncate](<https://pg-language-server.com/main/reference/rules/ban-truncate/index.md>) ✅ 🛠 | Truncating a table removes all rows and can cause data loss in production. | [pgfence/truncate](<https://github.com/flvmnt/pgfence>) |
| [banTruncateCascade](<https://pg-language-server.com/main/reference/rules/ban-truncate-cascade/index.md>) 🛠 | Using `TRUNCATE`'s `CASCADE` option will truncate any tables that are also foreign-keyed to the specified tables. | [squawk/ban-truncate-cascade](<https://squawkhq.com/docs/ban-truncate-cascade>) |
| [banUpdateWithoutWhere](<https://pg-language-server.com/main/reference/rules/ban-update-without-where/index.md>) ✅ | An `UPDATE` statement without a `WHERE` clause will modify all rows in the table. | [pgfence/update-in-migration](<https://github.com/flvmnt/pgfence>) |
| [changingColumnType](<https://pg-language-server.com/main/reference/rules/changing-column-type/index.md>) 🛠 | Changing a column type may require a table rewrite and break existing clients. | [squawk/changing-column-type](<https://squawkhq.com/docs/changing-column-type>) |
| [renamingColumn](<https://pg-language-server.com/main/reference/rules/renaming-column/index.md>) 🛠 | Renaming columns may break existing queries and application code. | [squawk/renaming-column](<https://squawkhq.com/docs/renaming-column>) |
| [renamingObject](<https://pg-language-server.com/main/reference/rules/renaming-object/index.md>) 🛠 | Renaming an object or an enum value may break existing clients. | [squawk/renaming-object](<https://squawkhq.com/docs/renaming-object>) |
| [renamingTable](<https://pg-language-server.com/main/reference/rules/renaming-table/index.md>) 🛠 | Renaming tables may break existing queries and application code. | [squawk/renaming-table](<https://squawkhq.com/docs/renaming-table>) |

## Performance

Code that works, but runs slower than it needs to.

| Rule | Description | Source |
| --- | --- | --- |
| [noCompositeOutParameter](<https://pg-language-server.com/main/reference/rules/no-composite-out-parameter/index.md>) | Composite `OUT` parameters of a PL/pgSQL function or procedure with other `OUT` parameters. | [plpgsql\_check/composite-out-not-single](<https://github.com/okbob/plpgsql_check>) |
| [noConstantExecute](<https://pg-language-server.com/main/reference/rules/no-constant-execute/index.md>) | A PL/pgSQL `EXECUTE` of a string constant without parameters, which can be a plain SQL statement. | [plpgsql\_check/execute-constant](<https://github.com/okbob/plpgsql_check>) |
| [noImplicitAssignmentCast](<https://pg-language-server.com/main/reference/rules/no-implicit-assignment-cast/index.md>) | A value of a PL/pgSQL function or `DO` block that is converted to the type of the variable it is assigned to each time it runs. | [plpgsql\_check/assign-cast-perf](<https://github.com/okbob/plpgsql_check>) |
| [preferAssignment](<https://pg-language-server.com/main/reference/rules/prefer-assignment/index.md>) | `SELECT expr INTO variable` without a `FROM` in a PL/pgSQL function or `DO` block, where an assignment `variable := expr` does the same. | [plpgsql\_check/select-into-assign](<https://github.com/okbob/plpgsql_check>) |
| [preferLowerVolatility](<https://pg-language-server.com/main/reference/rules/prefer-lower-volatility/index.md>) | A PL/pgSQL function that could be declared `STABLE` or `IMMUTABLE`. | [plpgsql\_check/volatility-too-high](<https://github.com/okbob/plpgsql_check>) |

## Safety

Valid code that may be dangerous against a live database: locks, rewrites, or blocking.

| Rule | Description | Source |
| --- | --- | --- |
| [addSerialColumn](<https://pg-language-server.com/main/reference/rules/add-serial-column/index.md>) ✅ 🛠 | Adding a column with a SERIAL type or GENERATED ALWAYS AS ... STORED causes a full table rewrite. | [eugene/E11](<https://kaveland.no/eugene/hints/E11/index.html>) |
| [addingFieldWithDefault](<https://pg-language-server.com/main/reference/rules/adding-field-with-default/index.md>) ✅ 🛠 | Adding a column with a DEFAULT value may lead to a table rewrite while holding an ACCESS EXCLUSIVE lock. | [squawk/adding-field-with-default](<https://squawkhq.com/docs/adding-field-with-default>) |
| [addingForeignKeyConstraint](<https://pg-language-server.com/main/reference/rules/adding-foreign-key-constraint/index.md>) ✅ 🛠 | Adding a foreign key constraint requires a table scan and a SHARE ROW EXCLUSIVE lock on both tables, which blocks writes. | [squawk/adding-foreign-key-constraint](<https://squawkhq.com/docs/adding-foreign-key-constraint>) |
| [addingNotNullField](<https://pg-language-server.com/main/reference/rules/adding-not-null-field/index.md>) ✅ 🛠 | Setting a column NOT NULL blocks reads while the table is scanned. | [squawk/adding-not-null-field](<https://squawkhq.com/docs/adding-not-null-field>) |
| [addingPrimaryKeyConstraint](<https://pg-language-server.com/main/reference/rules/adding-primary-key-constraint/index.md>) ✅ 🛠 | Adding a primary key constraint results in locks and table rewrites. | [squawk/adding-serial-primary-key-field](<https://squawkhq.com/docs/adding-serial-primary-key-field>) |
| [avoidAddingExclusionConstraint](<https://pg-language-server.com/main/reference/rules/avoid-adding-exclusion-constraint/index.md>) ✅ 🛠 | Adding an exclusion constraint acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/add-constraint-exclude](<https://github.com/flvmnt/pgfence>) |
| [avoidAttachingPartition](<https://pg-language-server.com/main/reference/rules/avoid-attaching-partition/index.md>) ✅ 🛠 | Attaching a partition acquires an `ACCESS EXCLUSIVE` lock on the partition. | [pgfence/attach-partition](<https://github.com/flvmnt/pgfence>) |
| [avoidCreateTrigger](<https://pg-language-server.com/main/reference/rules/avoid-create-trigger/index.md>) 🛠 | Creating a trigger acquires a `SHARE ROW EXCLUSIVE` lock on the table. | [pgfence/create-trigger](<https://github.com/flvmnt/pgfence>) |
| [avoidEnableDisableTrigger](<https://pg-language-server.com/main/reference/rules/avoid-enable-disable-trigger/index.md>) 🛠 | Enabling or disabling a trigger acquires a `SHARE ROW EXCLUSIVE` lock. | [pgfence/enable-disable-trigger](<https://github.com/flvmnt/pgfence>) |
| [avoidWideLockWindow](<https://pg-language-server.com/main/reference/rules/avoid-wide-lock-window/index.md>) ✅ 🛠 | Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window. | [pgfence/wide-lock-window](<https://github.com/flvmnt/pgfence>) |
| [banAlterDomainWithAddConstraint](<https://pg-language-server.com/main/reference/rules/ban-alter-domain-with-add-constraint/index.md>) 🛠 | Adding a constraint to a domain has poor support for online migrations. | [squawk/ban-alter-domain-with-add-constraint](<https://squawkhq.com/docs/ban-alter-domain-with-add-constraint>) |
| [banCreateDomainWithConstraint](<https://pg-language-server.com/main/reference/rules/ban-create-domain-with-constraint/index.md>) 🛠 | Domains with constraints have poor support for online migrations. | [squawk/ban-create-domain-with-constraint](<https://squawkhq.com/docs/ban-create-domain-with-constraint>) |
| [banDropTrigger](<https://pg-language-server.com/main/reference/rules/ban-drop-trigger/index.md>) 🛠 | Dropping a trigger acquires an `ACCESS EXCLUSIVE` lock on the table. | [pgfence/drop-trigger](<https://github.com/flvmnt/pgfence>) |
| [banVacuumFull](<https://pg-language-server.com/main/reference/rules/ban-vacuum-full/index.md>) ✅ 🛠 | `VACUUM FULL` rewrites the entire table and acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/vacuum-full](<https://github.com/flvmnt/pgfence>) |
| [constraintMissingNotValid](<https://pg-language-server.com/main/reference/rules/constraint-missing-not-valid/index.md>) 🛠 🔧 | Adding constraints without NOT VALID blocks all reads and writes. | [squawk/constraint-missing-not-valid](<https://squawkhq.com/docs/constraint-missing-not-valid>) |
| [disallowUniqueConstraint](<https://pg-language-server.com/main/reference/rules/disallow-unique-constraint/index.md>) 🛠 | Disallow adding a UNIQUE constraint without using an existing index. | [squawk/disallow-unique-constraint](<https://squawkhq.com/docs/disallow-unique-constraint>) |
| [lockTimeoutWarning](<https://pg-language-server.com/main/reference/rules/lock-timeout-warning/index.md>) ✅ 🛠 | Taking a dangerous lock without setting a lock timeout can cause indefinite blocking. | [eugene/E9](<https://kaveland.no/eugene/hints/E9/index.html>) |
| [multipleAlterTable](<https://pg-language-server.com/main/reference/rules/multiple-alter-table/index.md>) ✅ 🛠 | Multiple ALTER TABLE statements on the same table should be combined into a single statement. | [eugene/W12](<https://kaveland.no/eugene/hints/W12/index.html>) |
| [preferRobustStmts](<https://pg-language-server.com/main/reference/rules/prefer-robust-stmts/index.md>) 🛠 🔧 | Prefer statements with guards for robustness in migrations. | [squawk/prefer-robust-stmts](<https://squawkhq.com/docs/prefer-robust-stmts>) |
| [requireConcurrentDetachPartition](<https://pg-language-server.com/main/reference/rules/require-concurrent-detach-partition/index.md>) ✅ 🛠 | Detaching a partition without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/detach-partition](<https://github.com/flvmnt/pgfence>) |
| [requireConcurrentIndexCreation](<https://pg-language-server.com/main/reference/rules/require-concurrent-index-creation/index.md>) ✅ 🛠 🔧 | Creating indexes non-concurrently can lock the table for writes. | [squawk/require-concurrent-index-creation](<https://squawkhq.com/docs/require-concurrent-index-creation>) |
| [requireConcurrentIndexDeletion](<https://pg-language-server.com/main/reference/rules/require-concurrent-index-deletion/index.md>) 🛠 🔧 | Dropping indexes non-concurrently can lock the table for reads. | [squawk/require-concurrent-index-deletion](<https://squawkhq.com/docs/require-concurrent-index-deletion>) |
| [requireConcurrentRefreshMatview](<https://pg-language-server.com/main/reference/rules/require-concurrent-refresh-matview/index.md>) ✅ 🛠 🔧 | `REFRESH MATERIALIZED VIEW` without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/refresh-matview-blocking](<https://github.com/flvmnt/pgfence>) |
| [requireConcurrentReindex](<https://pg-language-server.com/main/reference/rules/require-concurrent-reindex/index.md>) ✅ 🛠 🔧 | `REINDEX` without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock on the table. | [pgfence/reindex-non-concurrent](<https://github.com/flvmnt/pgfence>) |
| [requireIdleInTransactionTimeout](<https://pg-language-server.com/main/reference/rules/require-idle-in-transaction-timeout/index.md>) 🛠 | Dangerous lock statements should be preceded by `SET idle_in_transaction_session_timeout`. | [pgfence/missing-idle-timeout](<https://github.com/flvmnt/pgfence>) |
| [requireSeparateConstraintValidation](<https://pg-language-server.com/main/reference/rules/require-separate-constraint-validation/index.md>) ✅ 🛠 | Validating a constraint in the same transaction it was added as `NOT VALID` defeats the purpose. | [pgfence/not-valid-validate-same-tx](<https://github.com/flvmnt/pgfence>) |
| [requireStatementTimeout](<https://pg-language-server.com/main/reference/rules/require-statement-timeout/index.md>) 🛠 | Dangerous lock statements should be preceded by `SET statement_timeout`. | [pgfence/missing-statement-timeout](<https://github.com/flvmnt/pgfence>) |
| [runningStatementWhileHoldingAccessExclusive](<https://pg-language-server.com/main/reference/rules/running-statement-while-holding-access-exclusive/index.md>) ✅ 🛠 | Running additional statements while holding an ACCESS EXCLUSIVE lock blocks all table access. | [eugene/E4](<https://kaveland.no/eugene/hints/E4/index.html>) |

## Security

Security issues in new DDL.

| Rule | Description | Source |
| --- | --- | --- |
| [noUnsafeDynamicSql](<https://pg-language-server.com/main/reference/rules/no-unsafe-dynamic-sql/index.md>) | A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it. | [plpgsql\_check/sql-injection](<https://github.com/okbob/plpgsql_check>) |
| [requireFunctionSearchPath](<https://pg-language-server.com/main/reference/rules/require-function-search-path/index.md>) | A SQL or PL/pgSQL function or procedure without a safe `search_path` of its own. | [plpgsql\_check/no-search-path](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/search-path-catalog-first](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/search-path-pg-temp](<https://github.com/okbob/plpgsql_check>) |

## Style

Schema design preferences. Not enabled by the recommended preset.

| Rule | Description | Source |
| --- | --- | --- |
| [banCharField](<https://pg-language-server.com/main/reference/rules/ban-char-field/index.md>) 🔧 | Using CHAR(n) or CHARACTER(n) types is discouraged. | [squawk/ban-char-field](<https://squawkhq.com/docs/ban-char-field>) |
| [creatingEnum](<https://pg-language-server.com/main/reference/rules/creating-enum/index.md>) | Creating enum types is not recommended for new applications. | [eugene/W13](<https://kaveland.no/eugene/hints/W13/index.html>) |
| [noRefcursorName](<https://pg-language-server.com/main/reference/rules/no-refcursor-name/index.md>) | A cursor name given as a string in a PL/pgSQL function or `DO` block, like `curs := 'mycursor'`. | [plpgsql\_check/refcursor-name](<https://github.com/okbob/plpgsql_check>) |
| [noReservedKeywordNames](<https://pg-language-server.com/main/reference/rules/no-reserved-keyword-names/index.md>) | A parameter, variable, alias or label of a PL/pgSQL function or `DO` block whose name is a reserved keyword of SQL. | [plpgsql\_check/reserved-keyword-param](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/reserved-keyword-variable](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/reserved-keyword-label](<https://github.com/okbob/plpgsql_check>) |
| [noShadowedParameters](<https://pg-language-server.com/main/reference/rules/no-shadowed-parameters/index.md>) | A variable of a PL/pgSQL function that has the name of a parameter of the function. | [plpgsql\_check/shadowed-parameter](<https://github.com/okbob/plpgsql_check>) |
| [noShadowedVariables](<https://pg-language-server.com/main/reference/rules/no-shadowed-variables/index.md>) | A variable of a PL/pgSQL function or `DO` block that has the name of a variable of an enclosing block. | [plpgsql\_check/shadowed-variable](<https://github.com/okbob/plpgsql_check>) |
| [preferBigInt](<https://pg-language-server.com/main/reference/rules/prefer-big-int/index.md>) | Prefer BIGINT over smaller integer types. | [squawk/prefer-big-int](<https://squawkhq.com/docs/prefer-big-int>) |
| [preferIdentity](<https://pg-language-server.com/main/reference/rules/prefer-identity/index.md>) | Prefer using IDENTITY columns over serial columns. | [squawk/prefer-identity](<https://squawkhq.com/docs/prefer-identity>) |
| [preferJsonb](<https://pg-language-server.com/main/reference/rules/prefer-jsonb/index.md>) 🔧 | Prefer JSONB over JSON types. | [eugene/E3](<https://kaveland.no/eugene/hints/E3/index.html>) |
| [preferTextField](<https://pg-language-server.com/main/reference/rules/prefer-text-field/index.md>) 🔧 | Prefer using TEXT over VARCHAR(n) types. | [squawk/prefer-text-field](<https://squawkhq.com/docs/prefer-text-field>) |
| [preferTimestamptz](<https://pg-language-server.com/main/reference/rules/prefer-timestamptz/index.md>) 🔧 | Prefer TIMESTAMPTZ over TIMESTAMP types. | [squawk/prefer-timestamptz](<https://squawkhq.com/docs/prefer-timestamptz>) |
| [requireColumnQualifier](<https://pg-language-server.com/main/reference/rules/require-column-qualifier/index.md>) | Columns in queries should be qualified with their table. | [plpgsql\_check/unqualified-column](<https://github.com/okbob/plpgsql_check>) |
| [requireEnumValueOrdering](<https://pg-language-server.com/main/reference/rules/require-enum-value-ordering/index.md>) 🛠 | `ALTER TYPE ... ADD VALUE` without `BEFORE` or `AFTER` appends the value to the end of the enum. | [squawk/require-enum-value-ordering](<https://squawkhq.com/docs/require-enum-value-ordering>) |
| [requireFunctionSchema](<https://pg-language-server.com/main/reference/rules/require-function-schema/index.md>) | Function calls should be schema-qualified. | [plpgsql\_check/unqualified-function](<https://github.com/okbob/plpgsql_check>) |
| [requireOperatorSchema](<https://pg-language-server.com/main/reference/rules/require-operator-schema/index.md>) | Operators should be schema-qualified. | [plpgsql\_check/unqualified-operator](<https://github.com/okbob/plpgsql_check>) |
| [requireRelationSchema](<https://pg-language-server.com/main/reference/rules/require-relation-schema/index.md>) | Relations in queries should be schema-qualified. | [plpgsql\_check/unqualified-table](<https://github.com/okbob/plpgsql_check>) |
| [requireTableSchema](<https://pg-language-server.com/main/reference/rules/require-table-schema/index.md>) | Table names in DDL should be schema-qualified. | [squawk/require-table-schema](<https://squawkhq.com/docs/require-table-schema>) |
| [requireTypeSchema](<https://pg-language-server.com/main/reference/rules/require-type-schema/index.md>) | Type names should be schema-qualified. | [plpgsql\_check/unqualified-type](<https://github.com/okbob/plpgsql_check>) |

## Typecheck

Code that fails at runtime because of names or types.

| Rule | Description | Source |
| --- | --- | --- |
| [ambiguousColumn](<https://pg-language-server.com/main/reference/rules/ambiguous-column/index.md>) ✅ 🔌 | An unqualified column name matches columns of more than one relation in scope. |  |
| [assignmentTypeMismatch](<https://pg-language-server.com/main/reference/rules/assignment-type-mismatch/index.md>) ✅ 🔌 | An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type. | [plpgsql\_check/assign-cast-no-assign](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/assign-cast-none](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/composite-to-scalar](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/scalar-to-composite](<https://github.com/okbob/plpgsql_check>) |
| [functionArgumentMismatch](<https://pg-language-server.com/main/reference/rules/function-argument-mismatch/index.md>) ✅ 🔌 | A function name and argument count exist, but its argument types do not select exactly one overload, or `CALL` selects a function that isn't a procedure. |  |
| [functionReturnTypeMismatch](<https://pg-language-server.com/main/reference/rules/function-return-type-mismatch/index.md>) ✅ 🔌 | The final statement of a SQL function doesn't return what the function is declared to return. |  |
| [generatedColumnAssignment](<https://pg-language-server.com/main/reference/rules/generated-column-assignment/index.md>) ✅ 🔌 | An `INSERT` or `UPDATE` assigns a value to a generated column or a `GENERATED ALWAYS` identity column. |  |
| [insertColumnMismatch](<https://pg-language-server.com/main/reference/rules/insert-column-mismatch/index.md>) ✅ 🔌 | An `INSERT` has a different number of target columns than values. |  |
| [intoTargetMismatch](<https://pg-language-server.com/main/reference/rules/into-target-mismatch/index.md>) ✅ 🔌 | A query of a PL/pgSQL function or `DO` block returns more or fewer columns than the variables it is assigned to. | [plpgsql\_check/into-target-count](<https://github.com/okbob/plpgsql_check>) |
| [invalidCallArgument](<https://pg-language-server.com/main/reference/rules/invalid-call-argument/index.md>) ✅ 🔌 | A `CALL` in a PL/pgSQL function or `DO` block passes something other than a variable to an output parameter of the procedure. | [plpgsql\_check/call-out-not-writable](<https://github.com/okbob/plpgsql_check>) |
| [invalidCast](<https://pg-language-server.com/main/reference/rules/invalid-cast/index.md>) ✅ 🔌 | An explicit cast is not permitted between the source and target types. |  |
| [invalidMerge](<https://pg-language-server.com/main/reference/rules/invalid-merge/index.md>) ✅ 🔌 | A `MERGE`, or `merge_action()`, that Postgres rejects. |  |
| [invalidSelectInto](<https://pg-language-server.com/main/reference/rules/invalid-select-into/index.md>) ✅ 🔌 | A `SELECT ... INTO` that Postgres rejects. |  |
| [invalidSequenceReference](<https://pg-language-server.com/main/reference/rules/invalid-sequence-reference/index.md>) ✅ 🔌 | `nextval`, `currval` or `setval` of a relation that isn't a sequence. | [plpgsql\_check/not-a-sequence](<https://github.com/okbob/plpgsql_check>) |
| [missingFromClauseEntry](<https://pg-language-server.com/main/reference/rules/missing-from-clause-entry/index.md>) ✅ 🔌 | A column is qualified with a name that is not in the `FROM` clause. |  |
| [noConstantAssignment](<https://pg-language-server.com/main/reference/rules/no-constant-assignment/index.md>) ✅ 🔌 | A `CONSTANT` variable passed to an output parameter of a procedure, or opened as a cursor without a name. | [plpgsql\_check/assign-constant](<https://github.com/okbob/plpgsql_check>) |
| [operatorTypeMismatch](<https://pg-language-server.com/main/reference/rules/operator-type-mismatch/index.md>) ✅ 🔌 | An operator exists by name but cannot be resolved for the operand types, or has multiple equally suitable candidates. |  |
| [plpgsqlReturnTypeMismatch](<https://pg-language-server.com/main/reference/rules/plpgsql-return-type-mismatch/index.md>) ✅ 🔌 | A PL/pgSQL function returns a row that doesn't match its declared result. | [plpgsql\_check/return-composite-mismatch](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/return-query-structure](<https://github.com/okbob/plpgsql_check>), [plpgsql\_check/return-next-type](<https://github.com/okbob/plpgsql_check>) |
| [plpgsqlTypeMismatch](<https://pg-language-server.com/main/reference/rules/plpgsql-type-mismatch/index.md>) ✅ 🔌 | A `FOREACH` loop of a PL/pgSQL function or `DO` block over a value that isn't an array, or with a loop variable that doesn't match its `SLICE`. | [plpgsql\_check/foreach-not-array](<https://github.com/okbob/plpgsql_check>) |
| [unknownColumn](<https://pg-language-server.com/main/reference/rules/unknown-column/index.md>) ✅ 🔌 | A column does not exist on the relation or record it is taken from. | [plpgsql\_check/record-no-field](<https://github.com/okbob/plpgsql_check>) |
| [unknownFunction](<https://pg-language-server.com/main/reference/rules/unknown-function/index.md>) ✅ 🔌 | No function with this name accepts this number of arguments. |  |
| [unknownRelation](<https://pg-language-server.com/main/reference/rules/unknown-relation/index.md>) ✅ 🔌 | A table, view, or materialized view does not exist. |  |
| [unknownSchema](<https://pg-language-server.com/main/reference/rules/unknown-schema/index.md>) ✅ 🔌 | A schema does not exist. |  |
| [unknownType](<https://pg-language-server.com/main/reference/rules/unknown-type/index.md>) ✅ 🔌 | A type does not exist. |  |
| [volatilityMismatch](<https://pg-language-server.com/main/reference/rules/volatility-mismatch/index.md>) 🔌 | A query in an `IMMUTABLE` or `STABLE` function that is more volatile than the function. | [plpgsql\_check/volatility-too-low](<https://github.com/okbob/plpgsql_check>) |

## Related work

Many rules come from these linters for Postgres migrations:

- [Eugene](<https://github.com/kaaveland/eugene>) lints and traces the locks of SQL migrations.
- [Squawk](<https://github.com/sbdchd/squawk>) lints Postgres migrations and SQL.
- [pgfence](<https://github.com/flvmnt/pgfence>) analyses lock modes, scores risks and suggests safe rewrites.

Other tools for safe schema changes are [Strong Migrations](<https://github.com/ankane/strong_migrations>) for Ruby on Rails and [pgroll](<https://github.com/xataio/pgroll>) for zero-downtime migrations.
