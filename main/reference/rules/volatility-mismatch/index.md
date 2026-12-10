# volatilityMismatch

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/volatilityMismatch`

**Sources**: inspired by [`plpgsql_check/volatility-too-low`](<https://github.com/okbob/plpgsql_check>)

## Description

A query in an `IMMUTABLE` or `STABLE` function that is more volatile than the function.

An `IMMUTABLE` function promises the same result for the same arguments, forever: it may not read tables or call `STABLE` or `VOLATILE` functions and operators. A `STABLE` function promises the same result within one statement: it may not call `VOLATILE` functions, like `random()` or `nextval()`. Postgres doesn't check the promise, it relies on it ([Function Volatility Categories](<https://www.postgresql.org/docs/current/xfunc-volatility.html>)):

- the planner computes a call of an `IMMUTABLE` function with constant arguments once, while planning ([`evaluate_function`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/optimizer/util/clauses.c#L4636>)), so a prepared statement or a cached plan keeps an outdated result,
- an index on an expression or a partition key accepts `IMMUTABLE` functions only, and gives wrong results when they don't keep their promise, like after a change of the time zone or of a table that the function reads,
- a `STABLE` function can be called once for an index scan instead of once per row, so a volatile call in it runs less often than written.

The rule checks the statements of `SQL` functions and the queries and expressions of PL/pgSQL functions, once per statement, against the volatility of the functions and operators they call and the tables they read, as the database has them. A data-modifying statement isn't reported, see `noWriteInStableFunction`, and nor are casts, `CURRENT_DATE` and the like, which the rule doesn't model, or calls whose function isn't certain.

Postgres accepts the function, and calls it as declared.

## Examples

### Invalid

```
create table settings (name text, value text);
create function setting(setting_name text) returns text immutable language sql
  as $$ select value from settings where name = setting_name $$;
```

```
code-block.sql:3:27 lint/volatilityMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! setting is declared IMMUTABLE, but reads a table, which is STABLE.

    1 │ create table settings (name text, value text);
    2 │ create function setting(setting_name text) returns text immutable language sql
  > 3 │   as $$ select value from settings where name = setting_name $$;
      │                           ^^^^^^^^
    4 │ 

  i Postgres may compute a call of an IMMUTABLE function once, while planning, and index expressions keep its results, so they can be outdated.

  i Declare the function STABLE, and check the functions that call it too.
```

### Valid

```
create table settings (name text, value text);
create function setting(setting_name text) returns text stable language sql
  as $$ select value from settings where name = setting_name $$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "volatilityMismatch": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore volatilityMismatch
```
