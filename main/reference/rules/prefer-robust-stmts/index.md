# preferRobustStmts

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Migrations only** · **Unsafe fix** · **Since** `0.15.0`  
**Diagnostic** `lint/preferRobustStmts`

**Sources**: inspired by [`squawk/prefer-robust-stmts`](<https://squawkhq.com/docs/prefer-robust-stmts>)

## Description

Prefer statements with guards for robustness in migrations.

When running migrations outside of transactions (e.g., CREATE INDEX CONCURRENTLY), statements should be made robust by using guards like IF NOT EXISTS or IF EXISTS. This allows migrations to be safely re-run if they fail partway through.

## Examples

### Invalid

```
CREATE INDEX CONCURRENTLY users_email_idx ON users (email);
```

```
code-block.sql:1:1 lint/preferRobustStmts  FIXABLE  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Concurrent index creation should use IF NOT EXISTS.

  > 1 │ CREATE INDEX CONCURRENTLY users_email_idx ON users (email);
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i Add IF NOT EXISTS to make the migration re-runnable if it fails.
```

```
DROP INDEX CONCURRENTLY users_email_idx;
```

```
code-block.sql:1:1 lint/preferRobustStmts  FIXABLE  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Concurrent drop should use IF EXISTS.

  > 1 │ DROP INDEX CONCURRENTLY users_email_idx;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i Add IF EXISTS to make the migration re-runnable if it fails.
```

```
CREATE TABLE users (id int);
```

```
code-block.sql:1:1 lint/preferRobustStmts  FIXABLE  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! CREATE TABLE should use IF NOT EXISTS.

  > 1 │ CREATE TABLE users (id int);
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i Add IF NOT EXISTS to make the migration re-runnable if it fails.
```

```
DROP TABLE users;
```

```
code-block.sql:1:1 lint/preferRobustStmts  FIXABLE  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! DROP TABLE should use IF EXISTS.

  > 1 │ DROP TABLE users;
      │ ^^^^^^^^^^^^^^^^^
    2 │ 

  i Add IF EXISTS to make the migration re-runnable if it fails.
```

### Valid

```
CREATE INDEX CONCURRENTLY IF NOT EXISTS users_email_idx ON users (email);
```

```
DROP INDEX CONCURRENTLY IF EXISTS users_email_idx;
```

```
CREATE TABLE IF NOT EXISTS users (id int);
```

```
DROP TABLE IF EXISTS users;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "preferRobustStmts": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore preferRobustStmts
```
