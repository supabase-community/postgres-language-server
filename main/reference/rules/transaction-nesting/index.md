# transactionNesting

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `0.15.0`  
**Diagnostic** `lint/transactionNesting`

**Sources**: inspired by [`squawk/transaction-nesting`](<https://squawkhq.com/docs/transaction-nesting>)

## Description

Detects problematic transaction nesting that could lead to unexpected behavior.

Transaction nesting issues occur when trying to start a transaction within an existing transaction, or trying to commit/rollback when not in a transaction. This can lead to unexpected behavior or errors in database migrations.

## Examples

### Invalid

```
BEGIN;
-- Migration tools already manage transactions
SELECT 1;
```

```
code-block.sql:1:1 lint/transactionNesting ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Transaction already managed by migration tool.

  > 1 │ BEGIN;
      │ ^^^^^^
    2 │ -- Migration tools already manage transactions
    3 │ SELECT 1;

  i Migration tools manage transactions automatically. Remove explicit transaction control.

  i Put migration statements in separate files to have them be in separate transactions.
```

```
SELECT 1;
COMMIT; -- No transaction to commit
```

```
code-block.sql:2:1 lint/transactionNesting ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Attempting to end transaction managed by migration tool.

    1 │ SELECT 1;
  > 2 │ COMMIT; -- No transaction to commit
      │ ^^^^^^^
    3 │ 

  i Migration tools manage transactions automatically. Remove explicit transaction control.

  i Put migration statements in separate files to have them be in separate transactions.
```

In migration sections that run without a transaction, like dbmate's `-- migrate:up transaction:false`, explicit transactions are fine. The rule only reports a `BEGIN` inside a transaction, and a `COMMIT` or `ROLLBACK` outside of one.

## How to configure

```
{
  "linter": {
    "rules": {
      "transactionNesting": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore transactionNesting
```
