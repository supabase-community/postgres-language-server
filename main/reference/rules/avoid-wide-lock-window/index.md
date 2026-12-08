# avoidWideLockWindow

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Recommended** · **Migrations only** · **Since** `0.25.0`  
**Diagnostic** `lint/avoidWideLockWindow`

**Sources**: inspired by [`pgfence/wide-lock-window`](<https://github.com/flvmnt/pgfence>)

## Description

Acquiring ACCESS EXCLUSIVE locks on multiple tables widens the lock window.

When a transaction holds an ACCESS EXCLUSIVE lock on one table and acquires another on a different table, both locks are held until the transaction commits. This increases the chance of blocking concurrent operations and causing downtime.

Split the operations into separate transactions to minimize the lock window.

## Examples

### Invalid

Acquiring locks on multiple tables in the same transaction:

```
ALTER TABLE users ADD COLUMN email TEXT;
ALTER TABLE orders ADD COLUMN total NUMERIC;
```

```
code-block.sql:2:1 lint/avoidWideLockWindow ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Acquiring a lock on public.orders while already holding ACCESS EXCLUSIVE locks on other tables.

    1 │ ALTER TABLE users ADD COLUMN email TEXT;
  > 2 │ ALTER TABLE orders ADD COLUMN total NUMERIC;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    3 │ 

  i This widens the lock window. Split into separate transactions to minimize lock duration.
```

### Valid

```
select 1;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "avoidWideLockWindow": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore avoidWideLockWindow
```
