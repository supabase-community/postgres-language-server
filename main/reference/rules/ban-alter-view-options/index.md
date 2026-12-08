# banAlterViewOptions

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Migrations only** · **Since** `Unreleased`  
**Diagnostic** `lint/banAlterViewOptions`

**Sources**: inspired by [`squawk/ban-alter-view-options`](<https://squawkhq.com/docs/ban-alter-view-options>)

## Description

Changing the options of a view may change behaviour for existing clients.

View options such as `security_barrier`, `security_invoker` and `check_option` decide with whose privileges the view reads its tables, which rows it returns, and which writes through it Postgres accepts.

## Examples

### Invalid

```
alter view active_users set (security_invoker = true);
```

```
code-block.sql:1:1 lint/banAlterViewOptions ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Changing the options of a view may change behaviour for existing clients.

  > 1 │ alter view active_users set (security_invoker = true);
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i The options decide with whose privileges the view runs, which rows it returns, and which writes through it Postgres accepts.

  i Check that existing clients work with the new options before changing them.
```

```
alter view active_users reset (security_barrier);
```

```
code-block.sql:1:1 lint/banAlterViewOptions ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Changing the options of a view may change behaviour for existing clients.

  > 1 │ alter view active_users reset (security_barrier);
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i The options decide with whose privileges the view runs, which rows it returns, and which writes through it Postgres accepts.

  i Check that existing clients work with the new options before changing them.
```

### Valid

```
alter view active_users rename to current_users;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "banAlterViewOptions": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore banAlterViewOptions
```
