# requireFunctionSearchPath

**Group** [`security`](<https://pg-language-server.com/main/reference/rules/#security>) · **Since** `Unreleased`  
**Diagnostic** `lint/requireFunctionSearchPath`

**Sources**: inspired by [`plpgsql_check/no-search-path`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/search-path-catalog-first`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/search-path-pg-temp`](<https://github.com/okbob/plpgsql_check>)

## Description

A SQL or PL/pgSQL function or procedure without a safe `search_path` of its own.

Without `SET search_path`, a function looks up the tables, functions, operators and types of its body through the `search_path` of the session that calls it. A caller who can create objects in a schema on that path, or temporary objects, can make the function use theirs instead. A `SECURITY DEFINER` function runs them with the privileges of its owner.

The rule reports a function that:

- doesn't set the `search_path`, or resets it again with a later `RESET`, `RESET ALL` or `SET ... TO DEFAULT` clause;
- lists `pg_catalog` after another schema, which can then shadow built-in functions, operators and types;
- doesn't list `pg_temp`, so Postgres searches the temporary schema of the session first, before every other schema, for tables, views and types ([`finalNamespacePath`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4236-L4237>)). This includes `SET search_path = ''`.

The rule reads the function as the file leaves it: an `ALTER FUNCTION` after it, matched by name and argument types, sets or resets its `search_path` too, also under the name that a later `RENAME TO` or `SET SCHEMA` gives it, and a `CREATE OR REPLACE` after it replaces its options, so only that statement is checked. Statements after a `DROP FUNCTION` of it or a `DROP SCHEMA ... CASCADE` of its schema are of another function. A statement for a procedure, like `ALTER PROCEDURE`, doesn't change a function, nor the reverse.

A `search_path` set `FROM CURRENT` is the one of the session that creates the function, which the rule doesn't know, so only a missing one is reported there. A SQL function with a SQL-standard body (`BEGIN ATOMIC` or `RETURN`) is skipped: Postgres resolves its names when it creates the function. Functions in other languages are skipped.

## Examples

### Invalid

```
create function app.balance(account int) returns numeric
language sql security definer
as 'select sum(amount) from app.transfers where transfers.account = balance.account';
```

```
code-block.sql:1:17 lint/requireFunctionSearchPath ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Function doesn't set the search_path.

  > 1 │ create function app.balance(account int) returns numeric
      │                 ^^^^^^^^^^^
    2 │ language sql security definer
    3 │ as 'select sum(amount) from app.transfers where transfers.account = balance.account';

  i It looks up the objects of its body through the search_path of the session that calls it, where a schema the caller can create objects in, or a temporary object, can shadow them.

  i As SECURITY DEFINER, it runs the objects it finds with the privileges of its owner.

  i Add SET search_path = pg_catalog, pg_temp, with the schemas it uses between them.
```

```
create function app.balance(account int) returns numeric
language sql security definer set search_path = app, pg_catalog, pg_temp
as 'select sum(amount) from transfers where transfers.account = balance.account';
```

```
code-block.sql:2:54 lint/requireFunctionSearchPath ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! pg_catalog isn't first on the search_path of the function.

    1 │ create function app.balance(account int) returns numeric
  > 2 │ language sql security definer set search_path = app, pg_catalog, pg_temp
      │                                                      ^^^^^^^^^^
    3 │ as 'select sum(amount) from transfers where transfers.account = balance.account';
    4 │ 

  i Built-in functions, operators and types can be shadowed by the objects of the schemas before it.

    1 │ create function app.balance(account int) returns numeric
  > 2 │ language sql security definer set search_path = app, pg_catalog, pg_temp
      │                                                 ^^^
    3 │ as 'select sum(amount) from transfers where transfers.account = balance.account';
    4 │ 

  i Move pg_catalog to the front.
```

### Valid

```
create function app.balance(account int) returns numeric
language sql security definer set search_path = pg_catalog, app, pg_temp
as 'select sum(amount) from transfers where transfers.account = balance.account';
```

## How to configure

```
{
  "linter": {
    "rules": {
      "requireFunctionSearchPath": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore requireFunctionSearchPath
```
