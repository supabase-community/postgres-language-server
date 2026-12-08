# banAlterDatabaseOptions

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Migrations only** · **Since** `Unreleased`  
**Diagnostic** `lint/banAlterDatabaseOptions`

**Sources**: inspired by [`squawk/ban-alter-database-options`](<https://squawkhq.com/docs/ban-alter-database-options>)

## Description

Changing the options or settings of a database may change behaviour for existing clients.

Database options such as `ALLOW_CONNECTIONS` or `CONNECTION LIMIT` decide whether clients can connect. `SET` and `RESET` change the settings of every new session in the database, e.g. the `search_path` or the time zone.

Renaming the database, changing its owner or its tablespace, and refreshing its collation version are not reported.

## Examples

### Invalid

```
alter database app set search_path to app, public;
```

```
code-block.sql:1:1 lint/banAlterDatabaseOptions ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Changing the settings of a database may change behaviour for existing clients.

  > 1 │ alter database app set search_path to app, public;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i The settings apply to every new session in the database, e.g. which schemas its queries find.

  i Check that the clients of the database work with the change before making it.
```

```
alter database app with connection limit 5;
```

```
code-block.sql:1:1 lint/banAlterDatabaseOptions ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Changing the options of a database may change behaviour for existing clients.

  > 1 │ alter database app with connection limit 5;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i The options decide whether and how many clients can connect to the database.

  i Check that the clients of the database work with the change before making it.
```

### Valid

```
alter database app rename to app_v2;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "banAlterDatabaseOptions": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore banAlterDatabaseOptions
```
