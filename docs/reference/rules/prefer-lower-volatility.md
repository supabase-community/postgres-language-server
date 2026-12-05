# preferLowerVolatility

**Group** [`performance`](../rules.md#performance) · **Since** `Unreleased`  
**Diagnostic** `lint/preferLowerVolatility`

**Sources**: inspired by [`plpgsql_check/volatility-too-high`](https://github.com/okbob/plpgsql_check)

## Description
A `VOLATILE` PL/pgSQL function that could be declared `STABLE`.

Functions are `VOLATILE` unless they declare otherwise, and Postgres calls a `VOLATILE`
function for every row and never in an index scan. A function that only reads, and calls
no volatile function, can be declared `STABLE`: then Postgres can call it once for an
index scan, like in `where created_at > last_import()`, and its queries share one snapshot
([Function Volatility Categories](https://www.postgresql.org/docs/current/xfunc-volatility.html)).

The rule reports a `VOLATILE` function when every query and expression of its body only
calls functions and operators that aren't volatile, as the database has them, and only
reads tables. It reports nothing when the function runs dynamic SQL, writes, raises a
notice, reads `PG_CONTEXT`, calls a procedure, reads a view, or calls a function whose
volatility isn't certain, and nothing for procedures and functions that return `void` or
a trigger. It doesn't tell whether the function could be `IMMUTABLE`.

A `STABLE` function sees the snapshot of the statement that calls it, not the changes
that statement makes. Check that the callers don't rely on them before you change it.

## Examples

### Invalid

```sql
create table users (id int, name text);
create function first_user_name() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end
$$;
```

```sh
code-block.sql:2:70 lint/preferLowerVolatility ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  i first_user_name only reads the database and calls nothing volatile, so it could be STABLE.
  
    1 │ create table users (id int, name text);
  > 2 │ create function first_user_name() returns text language plpgsql as $$
      │                                                                      
  > 3 │ begin
  > 4 │   return (select name from users order by id limit 1);
  > 5 │ end
  > 6 │ $$;
      │ 
    7 │ 
  
  i Postgres calls a VOLATILE function for every row, and never to compute the value of an index scan.
  
  i Declare it STABLE if its callers don't need it to see the changes of the statement that calls it, and check the functions that call it too.
  

```

### Valid

```sql
create table users (id int, name text);
create function first_user_name() returns text stable language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end
$$;
```

## How to configure
```json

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

```sql
-- pgls-ignore preferLowerVolatility
```
