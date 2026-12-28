# runningStatementWhileHoldingAccessExclusive

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Recommended** · **Migrations only** · **Since** `0.17.0`  
**Diagnostic** `lint/runningStatementWhileHoldingAccessExclusive`

**Sources**: inspired by [`eugene/E4`](<https://kaveland.no/eugene/hints/E4/index.html>)

## Description

Running additional statements while holding an ACCESS EXCLUSIVE lock blocks all table access.

When a transaction acquires an ACCESS EXCLUSIVE lock (e.g., via ALTER TABLE), it blocks all other operations on that table, including reads. Running additional statements in the same transaction extends the duration the lock is held, potentially blocking all database access to that table.

This is particularly problematic because:

- The lock blocks all SELECT, INSERT, UPDATE, DELETE operations
- The lock is held for the entire duration of all subsequent statements
- Even simple queries like SELECT COUNT(\*) can significantly extend lock time

To minimize blocking, run the ALTER TABLE in its own transaction and execute other operations in separate transactions.

Statements that only control the transaction or a setting, like COMMIT, SAVEPOINT or SET, take no time and are not reported.

## Examples

### Invalid

```
ALTER TABLE authors ADD COLUMN email TEXT;
SELECT COUNT(*) FROM authors;
```

```
code-block.sql:2:1 lint/runningStatementWhileHoldingAccessExclusive ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Running statement while holding ACCESS EXCLUSIVE lock.

    1 │ ALTER TABLE authors ADD COLUMN email TEXT;
  > 2 │ SELECT COUNT(*) FROM authors;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    3 │ 

  i This blocks all access to the table for the duration of this statement.

  i Run this statement in a separate transaction to minimize lock duration.
```

### Valid

```
-- Run ALTER TABLE alone, other queries in separate transactions
ALTER TABLE authors ADD COLUMN email TEXT;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "runningStatementWhileHoldingAccessExclusive": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore runningStatementWhileHoldingAccessExclusive
```
