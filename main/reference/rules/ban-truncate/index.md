# banTruncate

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Recommended** · **Migrations only** · **Since** `0.25.0`  
**Diagnostic** `lint/banTruncate`

**Sources**: inspired by [`pgfence/truncate`](<https://github.com/flvmnt/pgfence>)

## Description

Truncating a table removes all rows and can cause data loss in production.

`TRUNCATE` removes all rows of a table at once, without reading them. It takes an `ACCESS EXCLUSIVE` lock, which blocks reads and writes until the transaction ends. Only a `ROLLBACK` of that transaction brings the rows back. In a migration, this is almost always a mistake.

## Examples

### Invalid

```
truncate my_table;
```

```
code-block.sql:1:1 lint/banTruncate ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Truncating a table removes all rows and can cause data loss.

  > 1 │ truncate my_table;
      │ ^^^^^^^^^^^^^^^^^^
    2 │ 

  i Use DELETE with a WHERE clause instead, or ensure this is intentional and not part of a migration.
```

### Valid

```
delete from my_table where expired_at < now();
```

## How to configure

```
{
  "linter": {
    "rules": {
      "banTruncate": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore banTruncate
```
