# preferLowerVolatility

**Group** [`performance`](<https://pg-language-server.com/main/reference/rules/#performance>) · **Since** `Unreleased`  
**Diagnostic** `lint/preferLowerVolatility`

**Sources**: inspired by [`plpgsql_check/volatility-too-high`](<https://github.com/okbob/plpgsql_check>)

## Description

A PL/pgSQL function that could be declared `STABLE` or `IMMUTABLE`.

Functions are `VOLATILE` unless they declare otherwise, and Postgres calls a `VOLATILE` function for every row and never in an index scan. A function that only reads, and calls no volatile function, can be declared `STABLE`: then Postgres can call it once for an index scan, like in `where created_at > last_import()`, and its queries share one snapshot ([Function Volatility Categories](<https://www.postgresql.org/docs/current/xfunc-volatility.html>)). A function that reads no table and only calls `IMMUTABLE` functions and operators can be declared `IMMUTABLE`: then Postgres computes a call with constant arguments once, while planning, and it can be used in an index expression.

The rule reports a `VOLATILE` function when every query and expression of its body only calls functions and operators that aren't volatile, as the database has them, and only reads tables. It reports nothing when the function runs dynamic SQL, writes, raises a notice, reads `PG_CONTEXT`, calls a procedure, reads a view, or calls a function whose volatility isn't certain, and nothing for procedures and functions that return `void` or a trigger. It reports a `VOLATILE` or `STABLE` function as one that could be `IMMUTABLE` only when its body reads no table, every function and operator it calls is certain and `IMMUTABLE`, it casts only literals, and no value of it has a type that Postgres may convert with a function that isn't `IMMUTABLE`, like `timestamptz`, `date` or `regclass`.

The volatility is the one the file leaves the function with, like for `noWriteInStableFunction`: a later `ALTER FUNCTION` changes it, and a later `CREATE OR REPLACE` replaces the function, so only that statement is checked.

A `STABLE` function sees the snapshot of the statement that calls it, not the changes that statement makes. Check that the callers don't rely on them before you change it.

## Examples

### Invalid

```
create table users (id int, name text);
create function first_user_name() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end
$$;
```

```
code-block.sql:2:48 lint/preferLowerVolatility ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  i first_user_name only reads the database and calls nothing volatile, so it could be STABLE.

    1 │ create table users (id int, name text);
  > 2 │ create function first_user_name() returns text language plpgsql as $$
      │                                                ^^^^^^^^
    3 │ begin
    4 │   return (select name from users order by id limit 1);

  i Postgres calls a VOLATILE function for every row, and never to compute the value of an index scan.

  i Declare it STABLE if its callers don't need it to see the changes of the statement that calls it, and check the functions that call it too.
```

### Valid

```
create table users (id int, name text);
create function first_user_name() returns text stable language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "preferLowerVolatility": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore preferLowerVolatility
```
