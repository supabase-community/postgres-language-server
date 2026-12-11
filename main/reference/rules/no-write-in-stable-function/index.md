# noWriteInStableFunction

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noWriteInStableFunction`

**Sources**: inspired by [`plpgsql_check/write-in-readonly`](<https://github.com/okbob/plpgsql_check>)

## Description

A statement that writes in a `STABLE` or `IMMUTABLE` PL/pgSQL function.

A `STABLE` or `IMMUTABLE` function promises not to change the database, so PL/pgSQL runs its statements read-only and fails when it runs one that isn't ([`_SPI_execute_plan`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2653>), [`CommandIsReadOnly`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L94>)):

- `INSERT`, `UPDATE`, `DELETE` and `MERGE`, also in `FOR ... IN` and `RETURN QUERY`,
- a `SELECT` with a data-modifying `WITH`,
- a `SELECT ... FOR UPDATE` or `FOR SHARE` that locks rows of a table,
- any other statement that isn't a query, like `CREATE`, `SET`, `LOCK` or `CALL`.

It checks the query of a bound cursor where an `OPEN` or a `FOR` loop opens the cursor ([`SPI_cursor_open_internal`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L1744>)), and the statements of dynamic SQL whose query is a constant string, like `EXECUTE 'INSERT ...'`.

The volatility is the one the file leaves the function with: an `ALTER FUNCTION` after it, matched by name and argument types, changes it too, also under the name that a later `RENAME TO` or `SET SCHEMA` gives it, and a `CREATE OR REPLACE` after it replaces the function, so only that statement is checked. Statements after a `DROP FUNCTION` of it or a `DROP SCHEMA ... CASCADE` of its schema are of another function. A statement for a procedure, like `ALTER PROCEDURE`, doesn't change a function, nor the reverse.

Postgres accepts the function, so the mistake only shows when the statement runs. Other dynamic SQL and the functions that the statements call aren't checked.

## Examples

### Invalid

```
create function next_ticket() returns int stable language plpgsql as $$
declare
  ticket int;
begin
  update counters set value = value + 1 where name = 'ticket' returning value into ticket;
  return ticket;
end
$$;
```

```
code-block.sql:5:3 lint/noWriteInStableFunction ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × UPDATE can't run in a function declared STABLE.

    3 │   ticket int;
    4 │ begin
  > 5 │   update counters set value = value + 1 where name = 'ticket' returning value into ticket;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    6 │   return ticket;
    7 │ end

  i PL/pgSQL runs the statements of a STABLE or IMMUTABLE function read-only, and fails when it runs one that writes.

  i Declare the function VOLATILE, or move the statement out of it.
```

### Valid

```
create function next_ticket() returns int volatile language plpgsql as $$
declare
  ticket int;
begin
  update counters set value = value + 1 where name = 'ticket' returning value into ticket;
  return ticket;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noWriteInStableFunction": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noWriteInStableFunction
```
