# Rules

The rules of the Postgres Language Server, by group.

- ✅ The rule is part of the recommended preset.
- 🛠 The rule only runs on files inside the configured `migrations.migrationsDir`.
- 🔧 The rule can fix the issues it reports. Its page says whether the fix is safe.
- 🔌 The rule needs a database connection.

The Source column names the rule of another linter that a rule is ported from or inspired by. See [Related work](#related-work).

[//]: # (BEGIN RULES_INDEX)

## Correctness

Code that fails at runtime for reasons other than names or types.

| Rule | Description | Source |
| --- | --- | --- |
| [avoidAlterEnumAddValue](./rules/avoid-alter-enum-add-value.md) | `ALTER TYPE ... ADD VALUE` cannot run inside a transaction block in older Postgres versions. | [pgfence/alter-enum-add-value](https://github.com/flvmnt/pgfence) |
| [banConcurrentIndexCreationInTransaction](./rules/ban-concurrent-index-creation-in-transaction.md) ✅ | Concurrent index operations are not allowed within a transaction. | [squawk/ban-concurrent-index-creation-in-transaction](https://squawkhq.com/docs/ban-concurrent-index-creation-in-transaction) |
| [banDuplicateColumnAssignments](./rules/ban-duplicate-column-assignments.md) ✅ 🔧 | A column is assigned or declared more than once. | [squawk/ban-duplicate-column-assignments](https://squawkhq.com/docs/ban-duplicate-column-assignments) |
| [banNonTransactionalStatementInTransaction](./rules/ban-non-transactional-statement-in-transaction.md) ✅ | Statements that Postgres can't run inside a transaction block. |  |
| [banUncommittedTransaction](./rules/ban-uncommitted-transaction.md) ✅ 🛠 🔧 | A transaction is started but never committed or rolled back. | [squawk/ban-uncommitted-transaction](https://squawkhq.com/docs/ban-uncommitted-transaction) |
| [identifierTooLong](./rules/identifier-too-long.md) ✅ 🔧 | Identifiers longer than 63 bytes are silently truncated. | [squawk/identifier-too-long](https://squawkhq.com/docs/identifier-too-long) |
| [invalidDropTypeSignature](./rules/invalid-drop-type-signature.md) ✅ | `DROP TYPE` and `DROP DOMAIN` don't take a parameter list. |  |
| [invalidFormatString](./rules/invalid-format-string.md) ✅ | A `format()` call whose format string Postgres rejects. | [plpgsql_check/format-too-few-args](https://github.com/okbob/plpgsql_check), [plpgsql_check/format-unterminated](https://github.com/okbob/plpgsql_check), [plpgsql_check/format-bad-specifier](https://github.com/okbob/plpgsql_check), [plpgsql_check/format-arg-zero](https://github.com/okbob/plpgsql_check), [plpgsql_check/format-width-dollar](https://github.com/okbob/plpgsql_check), [plpgsql_check/format-out-of-range](https://github.com/okbob/plpgsql_check) |
| [noAutomaticVariableAssignment](./rules/no-automatic-variable-assignment.md) | Assignments to the variables that PL/pgSQL sets itself: the variable of an integer `FOR` loop, `FOUND` and the `TG_` variables. | [plpgsql_check/modified-auto-variable](https://github.com/okbob/plpgsql_check) |
| [noCopyClientInFunction](./rules/no-copy-client-in-function.md) ✅ | `COPY FROM STDIN` or `COPY TO STDOUT` in PL/pgSQL. | [plpgsql_check/copy-client](https://github.com/okbob/plpgsql_check) |
| [noIntoWithoutReturning](./rules/no-into-without-returning.md) ✅ | `INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`, `RETURN QUERY` or a cursor over a statement that returns no rows, or `EXECUTE` of a `SELECT INTO`. | [plpgsql_check/into-without-data](https://github.com/okbob/plpgsql_check) |
| [noLabeledExpression](./rules/no-labeled-expression.md) ✅ | An expression of a PL/pgSQL function or `DO` block that ends in a word Postgres reads as a label. | [plpgsql_check/expression-label](https://github.com/okbob/plpgsql_check) |
| [noMultiColumnExpression](./rules/no-multi-column-expression.md) ✅ | An expression of a PL/pgSQL function or `DO` block that returns several columns, like `x := 1, 2`. | [plpgsql_check/expr-column-count](https://github.com/okbob/plpgsql_check) |
| [noQueryInExpression](./rules/no-query-in-expression.md) | An expression of a PL/pgSQL function or `DO` block that is a query, like `x := a from t`. | [plpgsql_check/impure-expression](https://github.com/okbob/plpgsql_check) |
| [noReraiseOutsideHandler](./rules/no-reraise-outside-handler.md) ✅ | `RAISE` without parameters outside an exception handler. | [plpgsql_check/raise-outside-handler](https://github.com/okbob/plpgsql_check) |
| [noStackedDiagnosticsOutsideHandler](./rules/no-stacked-diagnostics-outside-handler.md) ✅ | `GET STACKED DIAGNOSTICS` outside an exception handler. | [plpgsql_check/getdiag-outside-handler](https://github.com/okbob/plpgsql_check) |
| [noTransactionControlInFunction](./rules/no-transaction-control-in-function.md) ✅ | Transaction control that PL/pgSQL rejects when it runs. | [plpgsql_check/commit-in-function](https://github.com/okbob/plpgsql_check), [plpgsql_check/commit-in-subtransaction](https://github.com/okbob/plpgsql_check), [plpgsql_check/sql-transaction-stmt](https://github.com/okbob/plpgsql_check) |
| [noUnassignedOutParameters](./rules/no-unassigned-out-parameters.md) ✅ | `OUT` parameters of a PL/pgSQL function or procedure that its body never assigns. | [plpgsql_check/unmodified-out](https://github.com/okbob/plpgsql_check) |
| [noUnassignedRecord](./rules/no-unassigned-record.md) ✅ | A `record` variable of a PL/pgSQL function or `DO` block whose fields are used before it is assigned. | [plpgsql_check/record-not-assigned](https://github.com/okbob/plpgsql_check) |
| [noUndefinedExecuteParameters](./rules/no-undefined-execute-parameters.md) ✅ | A `$n` in the SQL of a PL/pgSQL `EXECUTE` that its `USING` clause passes no value for. | [plpgsql_check/execute-missing-param](https://github.com/okbob/plpgsql_check) |
| [noUnreachableCode](./rules/no-unreachable-code.md) ✅ | Statements that control can never reach in a PL/pgSQL function or `DO` block. | [plpgsql_check/unreachable-code](https://github.com/okbob/plpgsql_check) |
| [noUnreadParameters](./rules/no-unread-parameters.md) | Parameters of a PL/pgSQL function or procedure that its body assigns but never reads. | [plpgsql_check/never-read-parameter](https://github.com/okbob/plpgsql_check) |
| [noUnreadVariables](./rules/no-unread-variables.md) ✅ | Variables of a PL/pgSQL function or `DO` block that are assigned but never read. | [plpgsql_check/never-read-variable](https://github.com/okbob/plpgsql_check) |
| [noUnusedExecuteParameters](./rules/no-unused-execute-parameters.md) | A value of the `USING` clause of a PL/pgSQL `EXECUTE` that its SQL never reads. | [plpgsql_check/execute-unused-using](https://github.com/okbob/plpgsql_check) |
| [noUnusedFormatArguments](./rules/no-unused-format-arguments.md) | A `format()` call passes an argument that its format string never reads. | [plpgsql_check/format-unused-args](https://github.com/okbob/plpgsql_check) |
| [noUnusedParameters](./rules/no-unused-parameters.md) ✅ | Parameters of a PL/pgSQL function or procedure that its body never uses. | [plpgsql_check/unused-parameter](https://github.com/okbob/plpgsql_check) |
| [noUnusedVariables](./rules/no-unused-variables.md) ✅ | Variables that a PL/pgSQL function or `DO` block declares but never uses. | [plpgsql_check/unused-variable](https://github.com/okbob/plpgsql_check) |
| [noWriteInStableFunction](./rules/no-write-in-stable-function.md) ✅ | A statement that writes in a `STABLE` or `IMMUTABLE` PL/pgSQL function. | [plpgsql_check/write-in-readonly](https://github.com/okbob/plpgsql_check) |
| [requireReturn](./rules/require-return.md) ✅ | PL/pgSQL functions whose control reaches the end of the body without a `RETURN`. | [plpgsql_check/missing-return](https://github.com/okbob/plpgsql_check) |
| [requireSelectInto](./rules/require-select-into.md) ✅ | A query in PL/pgSQL whose rows go nowhere. | [plpgsql_check/no-destination](https://github.com/okbob/plpgsql_check) |
| [transactionNesting](./rules/transaction-nesting.md) | Detects problematic transaction nesting that could lead to unexpected behavior. | [squawk/transaction-nesting](https://squawkhq.com/docs/transaction-nesting) |

## Destructive

Code that loses data or breaks existing clients.

| Rule | Description | Source |
| --- | --- | --- |
| [addingRequiredField](./rules/adding-required-field.md) 🛠 | Adding a new column that is NOT NULL and has no default value to an existing table effectively makes it required. | [squawk/adding-required-field](https://squawkhq.com/docs/adding-required-field) |
| [banAlterDatabaseOptions](./rules/ban-alter-database-options.md) 🛠 | Changing the options or settings of a database may change behaviour for existing clients. | [squawk/ban-alter-database-options](https://squawkhq.com/docs/ban-alter-database-options) |
| [banAlterExtension](./rules/ban-alter-extension.md) 🛠 | Updating an extension or removing an object from it may break existing clients. | [squawk/ban-alter-extension](https://squawkhq.com/docs/ban-alter-extension) |
| [banAlterFunctionOptions](./rules/ban-alter-function-options.md) 🛠 | Changing the options of a function, procedure or routine may change behaviour for existing clients. | [squawk/ban-alter-function-options](https://squawkhq.com/docs/ban-alter-function-options) |
| [banAlterGeneratedExpression](./rules/ban-alter-generated-expression.md) 🛠 | Adding a generated column or changing its expression may break existing clients. | [squawk/ban-alter-generated-expression](https://squawkhq.com/docs/ban-alter-generated-expression) |
| [banAlterIdentity](./rules/ban-alter-identity.md) 🛠 | Changing the identity of a column may break inserts from existing clients. | [squawk/ban-alter-identity](https://squawkhq.com/docs/ban-alter-identity) |
| [banAlterPolicyCondition](./rules/ban-alter-policy-condition.md) 🛠 | Changing the condition of a policy may change access for existing clients. | [squawk/ban-alter-policy-condition](https://squawkhq.com/docs/ban-alter-policy-condition) |
| [banAlterPolicyRoles](./rules/ban-alter-policy-roles.md) 🛠 | Changing the roles of a policy may change access for existing clients. | [squawk/ban-alter-policy-roles](https://squawkhq.com/docs/ban-alter-policy-roles) |
| [banAlterRoleOptions](./rules/ban-alter-role-options.md) 🛠 | Changing the options or settings of a role may change access or behaviour for existing clients. | [squawk/ban-alter-role-options](https://squawkhq.com/docs/ban-alter-role-options) |
| [banAlterRowLevelSecurity](./rules/ban-alter-row-level-security.md) 🛠 | Changing row level security on a table may change access for existing clients. | [squawk/ban-alter-row-level-security](https://squawkhq.com/docs/ban-alter-row-level-security) |
| [banAlterSystemOptions](./rules/ban-alter-system-options.md) 🛠 | Changing the server configuration may change behaviour for existing clients. | [squawk/ban-alter-system-options](https://squawkhq.com/docs/ban-alter-system-options) |
| [banAlterViewOptions](./rules/ban-alter-view-options.md) 🛠 | Changing the options of a view may change behaviour for existing clients. | [squawk/ban-alter-view-options](https://squawkhq.com/docs/ban-alter-view-options) |
| [banDeleteWithoutWhere](./rules/ban-delete-without-where.md) ✅ | A `DELETE` statement without a `WHERE` clause will remove all rows from the table. | [pgfence/delete-without-where](https://github.com/flvmnt/pgfence) |
| [banDropColumn](./rules/ban-drop-column.md) ✅ 🛠 | Dropping a column may break existing clients. | [squawk/ban-drop-column](https://squawkhq.com/docs/ban-drop-column) |
| [banDropConstraint](./rules/ban-drop-constraint.md) 🛠 | Dropping a constraint may break existing clients. | [squawk/ban-drop-constraint](https://squawkhq.com/docs/ban-drop-constraint) |
| [banDropDatabase](./rules/ban-drop-database.md) 🛠 | Dropping a database may break existing clients (and everything else, really). | [squawk/ban-drop-database](https://squawkhq.com/docs/ban-drop-database) |
| [banDropDefault](./rules/ban-drop-default.md) 🛠 | Dropping a column or domain default may break existing clients. | [squawk/ban-drop-default](https://squawkhq.com/docs/ban-drop-default) |
| [banDropDomain](./rules/ban-drop-domain.md) 🛠 | Dropping a domain may break existing clients. | [squawk/ban-drop-domain](https://squawkhq.com/docs/ban-drop-domain) |
| [banDropExtension](./rules/ban-drop-extension.md) 🛠 | Dropping an extension may break existing clients. | [squawk/ban-drop-extension](https://squawkhq.com/docs/ban-drop-extension) |
| [banDropFunction](./rules/ban-drop-function.md) 🛠 | Dropping a function, procedure, routine, or aggregate may break existing clients. | [squawk/ban-drop-function](https://squawkhq.com/docs/ban-drop-function) |
| [banDropGeneratedExpression](./rules/ban-drop-generated-expression.md) 🛠 | Dropping the expression of a generated column may break existing clients. | [squawk/ban-drop-generated-expression](https://squawkhq.com/docs/ban-drop-generated-expression) |
| [banDropNotNull](./rules/ban-drop-not-null.md) ✅ 🛠 | Dropping a NOT NULL constraint may break existing clients. | [squawk/ban-drop-not-null](https://squawkhq.com/docs/ban-drop-not-null) |
| [banDropPolicy](./rules/ban-drop-policy.md) 🛠 | Dropping a policy or rule may change behaviour for existing clients. | [squawk/ban-drop-policy](https://squawkhq.com/docs/ban-drop-policy) |
| [banDropSchema](./rules/ban-drop-schema.md) ✅ 🛠 | Dropping a schema may break existing clients, and with `CASCADE` removes all objects in it. | [pgfence/drop-schema](https://github.com/flvmnt/pgfence) |
| [banDropSequence](./rules/ban-drop-sequence.md) 🛠 | Dropping a sequence may break existing clients. | [squawk/ban-drop-sequence](https://squawkhq.com/docs/ban-drop-sequence) |
| [banDropTable](./rules/ban-drop-table.md) ✅ 🛠 | Dropping a table may break existing clients. | [squawk/ban-drop-table](https://squawkhq.com/docs/ban-drop-table) |
| [banDropType](./rules/ban-drop-type.md) 🛠 | Dropping a type, cast, operator, operator class, or operator family may break existing clients. | [squawk/ban-drop-type](https://squawkhq.com/docs/ban-drop-type) |
| [banDropView](./rules/ban-drop-view.md) 🛠 | Dropping a view or materialized view may break existing clients. | [squawk/ban-drop-view](https://squawkhq.com/docs/ban-drop-view) |
| [banReplaceViewFunction](./rules/ban-replace-view-function.md) 🛠 | Replacing a view, function, procedure, trigger, rule or aggregate may change behaviour for existing clients. | [squawk/ban-replace-view-function](https://squawkhq.com/docs/ban-replace-view-function) |
| [banReplicaIdentity](./rules/ban-replica-identity.md) 🛠 | Changing the replica identity of a table or a publication may break logical replication consumers. | [squawk/ban-replica-identity](https://squawkhq.com/docs/ban-replica-identity) |
| [banSetSchema](./rules/ban-set-schema.md) 🛠 | Moving an object to another schema may break existing clients. | [squawk/ban-set-schema](https://squawkhq.com/docs/ban-set-schema) |
| [banTruncate](./rules/ban-truncate.md) ✅ 🛠 | Truncating a table removes all rows and can cause data loss in production. | [pgfence/truncate](https://github.com/flvmnt/pgfence) |
| [banTruncateCascade](./rules/ban-truncate-cascade.md) 🛠 | Using `TRUNCATE`'s `CASCADE` option will truncate any tables that are also foreign-keyed to the specified tables. | [squawk/ban-truncate-cascade](https://squawkhq.com/docs/ban-truncate-cascade) |
| [banUpdateWithoutWhere](./rules/ban-update-without-where.md) ✅ | An `UPDATE` statement without a `WHERE` clause will modify all rows in the table. | [pgfence/update-in-migration](https://github.com/flvmnt/pgfence) |
| [changingColumnType](./rules/changing-column-type.md) 🛠 | Changing a column type may require a table rewrite and break existing clients. | [squawk/changing-column-type](https://squawkhq.com/docs/changing-column-type) |
| [renamingColumn](./rules/renaming-column.md) 🛠 | Renaming columns may break existing queries and application code. | [squawk/renaming-column](https://squawkhq.com/docs/renaming-column) |
| [renamingObject](./rules/renaming-object.md) 🛠 | Renaming an object or an enum value may break existing clients. | [squawk/renaming-object](https://squawkhq.com/docs/renaming-object) |
| [renamingTable](./rules/renaming-table.md) 🛠 | Renaming tables may break existing queries and application code. | [squawk/renaming-table](https://squawkhq.com/docs/renaming-table) |

## Performance

Code that works, but runs slower than it needs to.

| Rule | Description | Source |
| --- | --- | --- |
| [noCompositeOutParameter](./rules/no-composite-out-parameter.md) | Composite `OUT` parameters of a PL/pgSQL function or procedure with other `OUT` parameters. | [plpgsql_check/composite-out-not-single](https://github.com/okbob/plpgsql_check) |
| [noConstantExecute](./rules/no-constant-execute.md) | A PL/pgSQL `EXECUTE` of a string constant without parameters, which can be a plain SQL statement. | [plpgsql_check/execute-constant](https://github.com/okbob/plpgsql_check) |
| [noImplicitAssignmentCast](./rules/no-implicit-assignment-cast.md) | A value of a PL/pgSQL function or `DO` block that is converted to the type of the variable it is assigned to each time it runs. | [plpgsql_check/assign-cast-perf](https://github.com/okbob/plpgsql_check) |
| [preferAssignment](./rules/prefer-assignment.md) | `SELECT expr INTO variable` without a `FROM` in a PL/pgSQL function or `DO` block, where an assignment `variable := expr` does the same. | [plpgsql_check/select-into-assign](https://github.com/okbob/plpgsql_check) |
| [preferLowerVolatility](./rules/prefer-lower-volatility.md) | A PL/pgSQL function that could be declared `STABLE` or `IMMUTABLE`. | [plpgsql_check/volatility-too-high](https://github.com/okbob/plpgsql_check) |

## Safety

Valid code that may be dangerous against a live database: locks, rewrites, or blocking.

| Rule | Description | Source |
| --- | --- | --- |
| [addSerialColumn](./rules/add-serial-column.md) ✅ 🛠 | Adding a column with a SERIAL type or GENERATED ALWAYS AS ... STORED causes a full table rewrite. | [eugene/E11](https://kaveland.no/eugene/hints/E11/index.html) |
| [addingFieldWithDefault](./rules/adding-field-with-default.md) ✅ 🛠 | Adding a column with a DEFAULT value may lead to a table rewrite while holding an ACCESS EXCLUSIVE lock. | [squawk/adding-field-with-default](https://squawkhq.com/docs/adding-field-with-default) |
| [addingForeignKeyConstraint](./rules/adding-foreign-key-constraint.md) ✅ 🛠 | Adding a foreign key constraint requires a table scan and a SHARE ROW EXCLUSIVE lock on both tables, which blocks writes. | [squawk/adding-foreign-key-constraint](https://squawkhq.com/docs/adding-foreign-key-constraint) |
| [addingNotNullField](./rules/adding-not-null-field.md) ✅ 🛠 | Setting a column NOT NULL blocks reads while the table is scanned. | [squawk/adding-not-null-field](https://squawkhq.com/docs/adding-not-null-field) |
| [addingPrimaryKeyConstraint](./rules/adding-primary-key-constraint.md) ✅ 🛠 | Adding a primary key constraint results in locks and table rewrites. | [squawk/adding-serial-primary-key-field](https://squawkhq.com/docs/adding-serial-primary-key-field) |
| [avoidAddingExclusionConstraint](./rules/avoid-adding-exclusion-constraint.md) ✅ 🛠 | Adding an exclusion constraint acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/add-constraint-exclude](https://github.com/flvmnt/pgfence) |
| [avoidAttachingPartition](./rules/avoid-attaching-partition.md) ✅ 🛠 | Attaching a partition acquires an `ACCESS EXCLUSIVE` lock on the partition. | [pgfence/attach-partition](https://github.com/flvmnt/pgfence) |
| [avoidCreateTrigger](./rules/avoid-create-trigger.md) 🛠 | Creating a trigger acquires a `SHARE ROW EXCLUSIVE` lock on the table. | [pgfence/create-trigger](https://github.com/flvmnt/pgfence) |
| [avoidEnableDisableTrigger](./rules/avoid-enable-disable-trigger.md) 🛠 | Enabling or disabling a trigger acquires a `SHARE ROW EXCLUSIVE` lock. | [pgfence/enable-disable-trigger](https://github.com/flvmnt/pgfence) |
| [avoidWideLockWindow](./rules/avoid-wide-lock-window.md) ✅ 🛠 | Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window. | [pgfence/wide-lock-window](https://github.com/flvmnt/pgfence) |
| [banAlterDomainWithAddConstraint](./rules/ban-alter-domain-with-add-constraint.md) 🛠 | Adding a constraint to a domain has poor support for online migrations. | [squawk/ban-alter-domain-with-add-constraint](https://squawkhq.com/docs/ban-alter-domain-with-add-constraint) |
| [banCreateDomainWithConstraint](./rules/ban-create-domain-with-constraint.md) 🛠 | Domains with constraints have poor support for online migrations. | [squawk/ban-create-domain-with-constraint](https://squawkhq.com/docs/ban-create-domain-with-constraint) |
| [banDropTrigger](./rules/ban-drop-trigger.md) 🛠 | Dropping a trigger acquires an `ACCESS EXCLUSIVE` lock on the table. | [pgfence/drop-trigger](https://github.com/flvmnt/pgfence) |
| [banVacuumFull](./rules/ban-vacuum-full.md) ✅ 🛠 | `VACUUM FULL` rewrites the entire table and acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/vacuum-full](https://github.com/flvmnt/pgfence) |
| [constraintMissingNotValid](./rules/constraint-missing-not-valid.md) 🛠 🔧 | Adding constraints without NOT VALID blocks all reads and writes. | [squawk/constraint-missing-not-valid](https://squawkhq.com/docs/constraint-missing-not-valid) |
| [disallowUniqueConstraint](./rules/disallow-unique-constraint.md) 🛠 | Disallow adding a UNIQUE constraint without using an existing index. | [squawk/disallow-unique-constraint](https://squawkhq.com/docs/disallow-unique-constraint) |
| [lockTimeoutWarning](./rules/lock-timeout-warning.md) ✅ 🛠 | Taking a dangerous lock without setting a lock timeout can cause indefinite blocking. | [eugene/E9](https://kaveland.no/eugene/hints/E9/index.html) |
| [multipleAlterTable](./rules/multiple-alter-table.md) ✅ 🛠 | Multiple ALTER TABLE statements on the same table should be combined into a single statement. | [eugene/W12](https://kaveland.no/eugene/hints/W12/index.html) |
| [preferRobustStmts](./rules/prefer-robust-stmts.md) 🛠 🔧 | Prefer statements with guards for robustness in migrations. | [squawk/prefer-robust-stmts](https://squawkhq.com/docs/prefer-robust-stmts) |
| [requireConcurrentDetachPartition](./rules/require-concurrent-detach-partition.md) ✅ 🛠 | Detaching a partition without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/detach-partition](https://github.com/flvmnt/pgfence) |
| [requireConcurrentIndexCreation](./rules/require-concurrent-index-creation.md) ✅ 🛠 🔧 | Creating indexes non-concurrently can lock the table for writes. | [squawk/require-concurrent-index-creation](https://squawkhq.com/docs/require-concurrent-index-creation) |
| [requireConcurrentIndexDeletion](./rules/require-concurrent-index-deletion.md) 🛠 🔧 | Dropping indexes non-concurrently can lock the table for reads. | [squawk/require-concurrent-index-deletion](https://squawkhq.com/docs/require-concurrent-index-deletion) |
| [requireConcurrentRefreshMatview](./rules/require-concurrent-refresh-matview.md) ✅ 🛠 🔧 | `REFRESH MATERIALIZED VIEW` without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock. | [pgfence/refresh-matview-blocking](https://github.com/flvmnt/pgfence) |
| [requireConcurrentReindex](./rules/require-concurrent-reindex.md) ✅ 🛠 🔧 | `REINDEX` without `CONCURRENTLY` acquires an `ACCESS EXCLUSIVE` lock on the table. | [pgfence/reindex-non-concurrent](https://github.com/flvmnt/pgfence) |
| [requireIdleInTransactionTimeout](./rules/require-idle-in-transaction-timeout.md) 🛠 | Dangerous lock statements should be preceded by `SET idle_in_transaction_session_timeout`. | [pgfence/missing-idle-timeout](https://github.com/flvmnt/pgfence) |
| [requireSeparateConstraintValidation](./rules/require-separate-constraint-validation.md) ✅ 🛠 | Validating a constraint in the same transaction it was added as `NOT VALID` defeats the purpose. | [pgfence/not-valid-validate-same-tx](https://github.com/flvmnt/pgfence) |
| [requireStatementTimeout](./rules/require-statement-timeout.md) 🛠 | Dangerous lock statements should be preceded by `SET statement_timeout`. | [pgfence/missing-statement-timeout](https://github.com/flvmnt/pgfence) |
| [runningStatementWhileHoldingAccessExclusive](./rules/running-statement-while-holding-access-exclusive.md) ✅ 🛠 | Running additional statements while holding an ACCESS EXCLUSIVE lock blocks all table access. | [eugene/E4](https://kaveland.no/eugene/hints/E4/index.html) |

## Security

Security issues in new DDL.

| Rule | Description | Source |
| --- | --- | --- |
| [noUnsafeDynamicSql](./rules/no-unsafe-dynamic-sql.md) | A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it. | [plpgsql_check/sql-injection](https://github.com/okbob/plpgsql_check) |
| [requireFunctionSearchPath](./rules/require-function-search-path.md) | A SQL or PL/pgSQL function or procedure without a safe `search_path` of its own. | [plpgsql_check/no-search-path](https://github.com/okbob/plpgsql_check), [plpgsql_check/search-path-catalog-first](https://github.com/okbob/plpgsql_check), [plpgsql_check/search-path-pg-temp](https://github.com/okbob/plpgsql_check) |

## Style

Schema design preferences. Not enabled by the recommended preset.

| Rule | Description | Source |
| --- | --- | --- |
| [banCharField](./rules/ban-char-field.md) 🔧 | Using CHAR(n) or CHARACTER(n) types is discouraged. | [squawk/ban-char-field](https://squawkhq.com/docs/ban-char-field) |
| [creatingEnum](./rules/creating-enum.md) | Creating enum types is not recommended for new applications. | [eugene/W13](https://kaveland.no/eugene/hints/W13/index.html) |
| [noRefcursorName](./rules/no-refcursor-name.md) | A cursor name given as a string in a PL/pgSQL function or `DO` block, like `curs := 'mycursor'`. | [plpgsql_check/refcursor-name](https://github.com/okbob/plpgsql_check) |
| [noReservedKeywordNames](./rules/no-reserved-keyword-names.md) | A parameter, variable, alias or label of a PL/pgSQL function or `DO` block whose name is a reserved keyword of SQL. | [plpgsql_check/reserved-keyword-param](https://github.com/okbob/plpgsql_check), [plpgsql_check/reserved-keyword-variable](https://github.com/okbob/plpgsql_check), [plpgsql_check/reserved-keyword-label](https://github.com/okbob/plpgsql_check) |
| [noShadowedParameters](./rules/no-shadowed-parameters.md) | A variable of a PL/pgSQL function that has the name of a parameter of the function. | [plpgsql_check/shadowed-parameter](https://github.com/okbob/plpgsql_check) |
| [noShadowedVariables](./rules/no-shadowed-variables.md) | A variable of a PL/pgSQL function or `DO` block that has the name of a variable of an enclosing block. | [plpgsql_check/shadowed-variable](https://github.com/okbob/plpgsql_check) |
| [preferBigInt](./rules/prefer-big-int.md) | Prefer BIGINT over smaller integer types. | [squawk/prefer-big-int](https://squawkhq.com/docs/prefer-big-int) |
| [preferIdentity](./rules/prefer-identity.md) | Prefer using IDENTITY columns over serial columns. | [squawk/prefer-identity](https://squawkhq.com/docs/prefer-identity) |
| [preferJsonb](./rules/prefer-jsonb.md) 🔧 | Prefer JSONB over JSON types. | [eugene/E3](https://kaveland.no/eugene/hints/E3/index.html) |
| [preferTextField](./rules/prefer-text-field.md) 🔧 | Prefer using TEXT over VARCHAR(n) types. | [squawk/prefer-text-field](https://squawkhq.com/docs/prefer-text-field) |
| [preferTimestamptz](./rules/prefer-timestamptz.md) 🔧 | Prefer TIMESTAMPTZ over TIMESTAMP types. | [squawk/prefer-timestamptz](https://squawkhq.com/docs/prefer-timestamptz) |
| [requireColumnQualifier](./rules/require-column-qualifier.md) | Columns in queries should be qualified with their table. | [plpgsql_check/unqualified-column](https://github.com/okbob/plpgsql_check) |
| [requireEnumValueOrdering](./rules/require-enum-value-ordering.md) 🛠 | `ALTER TYPE ... ADD VALUE` without `BEFORE` or `AFTER` appends the value to the end of the enum. | [squawk/require-enum-value-ordering](https://squawkhq.com/docs/require-enum-value-ordering) |
| [requireFunctionSchema](./rules/require-function-schema.md) | Function calls should be schema-qualified. | [plpgsql_check/unqualified-function](https://github.com/okbob/plpgsql_check) |
| [requireOperatorSchema](./rules/require-operator-schema.md) | Operators should be schema-qualified. | [plpgsql_check/unqualified-operator](https://github.com/okbob/plpgsql_check) |
| [requireRelationSchema](./rules/require-relation-schema.md) | Relations in queries should be schema-qualified. | [plpgsql_check/unqualified-table](https://github.com/okbob/plpgsql_check) |
| [requireTableSchema](./rules/require-table-schema.md) | Table names in DDL should be schema-qualified. | [squawk/require-table-schema](https://squawkhq.com/docs/require-table-schema) |
| [requireTypeSchema](./rules/require-type-schema.md) | Type names should be schema-qualified. | [plpgsql_check/unqualified-type](https://github.com/okbob/plpgsql_check) |

## Typecheck

Code that fails at runtime because of names or types.

| Rule | Description | Source |
| --- | --- | --- |
| [ambiguousColumn](./rules/ambiguous-column.md) ✅ 🔌 | An unqualified column name matches columns of more than one relation in scope. |  |
| [assignmentTypeMismatch](./rules/assignment-type-mismatch.md) ✅ 🔌 | An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type. | [plpgsql_check/assign-cast-no-assign](https://github.com/okbob/plpgsql_check), [plpgsql_check/assign-cast-none](https://github.com/okbob/plpgsql_check), [plpgsql_check/composite-to-scalar](https://github.com/okbob/plpgsql_check), [plpgsql_check/scalar-to-composite](https://github.com/okbob/plpgsql_check) |
| [functionArgumentMismatch](./rules/function-argument-mismatch.md) ✅ 🔌 | A function name and argument count exist, but its argument types do not select exactly one overload, or `CALL` selects a function that isn't a procedure. |  |
| [functionReturnTypeMismatch](./rules/function-return-type-mismatch.md) ✅ 🔌 | The final statement of a SQL function doesn't return what the function is declared to return. |  |
| [generatedColumnAssignment](./rules/generated-column-assignment.md) ✅ 🔌 | An `INSERT` or `UPDATE` assigns a value to a generated column or a `GENERATED ALWAYS` identity column. |  |
| [insertColumnMismatch](./rules/insert-column-mismatch.md) ✅ 🔌 | An `INSERT` has a different number of target columns than values. |  |
| [intoTargetMismatch](./rules/into-target-mismatch.md) ✅ 🔌 | A query of a PL/pgSQL function or `DO` block returns more or fewer columns than the variables it is assigned to. | [plpgsql_check/into-target-count](https://github.com/okbob/plpgsql_check) |
| [invalidCallArgument](./rules/invalid-call-argument.md) ✅ 🔌 | A `CALL` in a PL/pgSQL function or `DO` block passes something other than a variable to an output parameter of the procedure. | [plpgsql_check/call-out-not-writable](https://github.com/okbob/plpgsql_check) |
| [invalidCast](./rules/invalid-cast.md) ✅ 🔌 | An explicit cast is not permitted between the source and target types. |  |
| [invalidMerge](./rules/invalid-merge.md) ✅ 🔌 | A `MERGE`, or `merge_action()`, that Postgres rejects. |  |
| [invalidSelectInto](./rules/invalid-select-into.md) ✅ 🔌 | A `SELECT ... INTO` that Postgres rejects. |  |
| [invalidSequenceReference](./rules/invalid-sequence-reference.md) ✅ 🔌 | `nextval`, `currval` or `setval` of a relation that isn't a sequence. | [plpgsql_check/not-a-sequence](https://github.com/okbob/plpgsql_check) |
| [missingFromClauseEntry](./rules/missing-from-clause-entry.md) ✅ 🔌 | A column is qualified with a name that is not in the `FROM` clause. |  |
| [noConstantAssignment](./rules/no-constant-assignment.md) ✅ 🔌 | A `CONSTANT` variable passed to an output parameter of a procedure, or opened as a cursor without a name. | [plpgsql_check/assign-constant](https://github.com/okbob/plpgsql_check) |
| [operatorTypeMismatch](./rules/operator-type-mismatch.md) ✅ 🔌 | An operator exists by name but cannot be resolved for the operand types, or has multiple equally suitable candidates. |  |
| [plpgsqlReturnTypeMismatch](./rules/plpgsql-return-type-mismatch.md) ✅ 🔌 | A PL/pgSQL function returns a row that doesn't match its declared result. | [plpgsql_check/return-composite-mismatch](https://github.com/okbob/plpgsql_check), [plpgsql_check/return-query-structure](https://github.com/okbob/plpgsql_check), [plpgsql_check/return-next-type](https://github.com/okbob/plpgsql_check) |
| [plpgsqlTypeMismatch](./rules/plpgsql-type-mismatch.md) ✅ 🔌 | A `FOREACH` loop of a PL/pgSQL function or `DO` block over a value that isn't an array, or with a loop variable that doesn't match its `SLICE`. | [plpgsql_check/foreach-not-array](https://github.com/okbob/plpgsql_check) |
| [unknownColumn](./rules/unknown-column.md) ✅ 🔌 | A column does not exist on the relation or record it is taken from. | [plpgsql_check/record-no-field](https://github.com/okbob/plpgsql_check) |
| [unknownFunction](./rules/unknown-function.md) ✅ 🔌 | No function with this name accepts this number of arguments. |  |
| [unknownRelation](./rules/unknown-relation.md) ✅ 🔌 | A table, view, or materialized view does not exist. |  |
| [unknownSchema](./rules/unknown-schema.md) ✅ 🔌 | A schema does not exist. |  |
| [unknownType](./rules/unknown-type.md) ✅ 🔌 | A type does not exist. |  |
| [volatilityMismatch](./rules/volatility-mismatch.md) 🔌 | A query in an `IMMUTABLE` or `STABLE` function that is more volatile than the function. | [plpgsql_check/volatility-too-low](https://github.com/okbob/plpgsql_check) |

[//]: # (END RULES_INDEX)

## Related work

Many rules come from these linters for Postgres migrations:

- [Eugene](https://github.com/kaaveland/eugene) lints and traces the locks of SQL migrations.
- [Squawk](https://github.com/sbdchd/squawk) lints Postgres migrations and SQL.
- [pgfence](https://github.com/flvmnt/pgfence) analyses lock modes, scores risks and suggests safe rewrites.

Other tools for safe schema changes are [Strong Migrations](https://github.com/ankane/strong_migrations) for Ruby on Rails and [pgroll](https://github.com/xataio/pgroll) for zero-downtime migrations.
