# addingFieldWithDefault

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Recommended** · **Migrations only** · **Since** `0.15.0`  
**Diagnostic** `lint/addingFieldWithDefault`

**Sources**: inspired by [`squawk/adding-field-with-default`](<https://squawkhq.com/docs/adding-field-with-default>)

## Description

Adding a column with a DEFAULT value may lead to a table rewrite while holding an ACCESS EXCLUSIVE lock.

In Postgres versions before 11, adding a column with a DEFAULT value causes a full table rewrite, which holds an ACCESS EXCLUSIVE lock on the table and blocks all reads and writes.

In Postgres 11+, this behavior was optimized for non-volatile defaults. However:

- Volatile default values (like random() or custom functions) still cause table rewrites
- Stored generated columns (GENERATED ALWAYS AS ... STORED) always require table rewrites
- Non-volatile defaults are safe in Postgres 11+

The server version and the volatility of the functions, operators and casts of a default come from the database. Without a connection, or when the volatility of a default isn't known, the rule assumes that it rewrites the table.

`DEFAULT NULL` is the same as no default, so it doesn't rewrite the table.

Virtual generated columns (Postgres 18) are computed when rows are read, so adding one doesn't rewrite the table.

## Examples

### Invalid

```
ALTER TABLE "core_recipe" ADD COLUMN "foo" integer DEFAULT 10;
```

```
code-block.sql:1:1 lint/addingFieldWithDefault ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Adding a column with a DEFAULT value causes a table rewrite.

  > 1 │ ALTER TABLE "core_recipe" ADD COLUMN "foo" integer DEFAULT 10;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i This operation requires an ACCESS EXCLUSIVE lock and rewrites the entire table.

  i Add the column without a default, then set the default in a separate statement.
```

### Valid

```
ALTER TABLE "core_recipe" ADD COLUMN "foo" integer;
ALTER TABLE "core_recipe" ALTER COLUMN "foo" SET DEFAULT 10;
-- Then backfill and add NOT NULL constraint if needed
```

## How to configure

```
{
  "linter": {
    "rules": {
      "addingFieldWithDefault": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore addingFieldWithDefault
```
