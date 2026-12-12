# noIntoWithoutReturning

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noIntoWithoutReturning`

**Sources**: inspired by [`plpgsql_check/into-without-data`](<https://github.com/okbob/plpgsql_check>)

## Description

`INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`, `RETURN QUERY` or a cursor over a statement that returns no rows, or `EXECUTE` of a `SELECT INTO`.

In PL/pgSQL, `INTO` stores the first row that a statement returns in variables. An `INSERT`, `UPDATE`, `DELETE` or `MERGE` only returns rows with `RETURNING`, so with `INTO` and without `RETURNING` PL/pgSQL fails when it runs the statement ([`exec_stmt_execsql`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4360>)). Postgres accepts the function, so the mistake only shows when the statement runs.

`RETURN QUERY` fails the same way for a statement that returns no rows: a `SELECT INTO`, which creates a table, or an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING` ([`exec_stmt_return_query`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3544>)), also for the constant string of a `RETURN QUERY EXECUTE`.

A cursor can't be opened over such a statement either: `OPEN`, also of a bound cursor, and a `FOR` loop over a query or a cursor fail with "cannot open INSERT query as cursor" ([`SPI_cursor_open_internal`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L1612>)), also for the constant string of `OPEN ... FOR EXECUTE` and `FOR ... IN EXECUTE`, and so does `INTO` on the constant string of an `EXECUTE` ([`exec_stmt_dynexecute`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4553>)). The query of a bound cursor is checked where an `OPEN` or a `FOR` loop opens the cursor.

Utility statements return no rows either, except `EXPLAIN`, `SHOW`, and `CALL`, `FETCH` and `EXECUTE` depending on what they run ([`UtilityReturnsTuples`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2044>)). So a cursor and `RETURN QUERY` can't run a transaction command, `COPY` or DDL, or a `CALL` of a procedure without output parameters, whose result type isn't `record` (with the catalog, when every procedure of its name has none). A cursor can't be opened over a constant string with several statements or none ("cannot open multi-query plan as cursor"). `RETURN QUERY EXECUTE` runs each statement of the string, which must all return rows, and fails on one without a statement, like `''` ("empty query does not return tuples"). The `INTO` of an `EXECUTE` takes the rows of the last one.

`EXECUTE` fails on a `SELECT INTO` as the last statement of the string, which sets its result: "EXECUTE of SELECT ... INTO is not implemented" ([`exec_stmt_dynexecute`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4505>)). Use `EXECUTE ... INTO` to store the row in variables, or `CREATE TABLE ... AS`.

To count the rows that the statement changed, use `GET DIAGNOSTICS ... = ROW_COUNT`.

## Examples

### Invalid

```
create function add_order(customer int) returns int language plpgsql as $$
declare
  new_id int;
begin
  insert into orders (customer_id) values (customer) into new_id;
  return new_id;
end
$$;
```

```
code-block.sql:5:3 lint/noIntoWithoutReturning ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × This INSERT has INTO but no RETURNING.

    3 │   new_id int;
    4 │ begin
  > 5 │   insert into orders (customer_id) values (customer) into new_id;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    6 │   return new_id;
    7 │ end

  i Without RETURNING it returns no rows, so PL/pgSQL fails when it runs it.

  i Add RETURNING with the values to store, or use GET DIAGNOSTICS for the number of rows.
```

### Valid

```
create function add_order(customer int) returns int language plpgsql as $$
declare
  new_id int;
begin
  insert into orders (customer_id) values (customer) returning id into new_id;
  return new_id;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noIntoWithoutReturning": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noIntoWithoutReturning
```
