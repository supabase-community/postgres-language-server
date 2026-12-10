# noCopyClientInFunction

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noCopyClientInFunction`

**Sources**: inspired by [`plpgsql_check/copy-client`](<https://github.com/okbob/plpgsql_check>)

## Description

`COPY FROM STDIN` or `COPY TO STDOUT` in PL/pgSQL.

`COPY` from or to the client needs the client's connection, which a function, procedure or `DO` block doesn't have. PL/pgSQL fails when it runs the statement ([`_SPI_execute_plan`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2636>)). Postgres accepts the function, so the mistake only shows when the statement runs.

The same holds for a constant string of `EXECUTE`, like `EXECUTE 'COPY t TO STDOUT'` ([`exec_stmt_dynexecute`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4524>)). Other dynamic SQL isn't checked.

`COPY` from or to a file or a program on the server works, as the server reads or writes it.

## Examples

### Invalid

```
create function export_orders() returns void language plpgsql as $$
begin
  copy orders to stdout;
end
$$;
```

```
code-block.sql:3:3 lint/noCopyClientInFunction ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × PL/pgSQL can't COPY from or to the client.

    1 │ create function export_orders() returns void language plpgsql as $$
    2 │ begin
  > 3 │   copy orders to stdout;
      │   ^^^^^^^^^^^^^^^^^^^^^^
    4 │ end
    5 │ $$;

  i It fails when it runs: a function has no connection to the client to read from or write to.

  i Copy from or to a file on the server, or run the COPY from the client.
```

### Valid

```
create function export_orders() returns void language plpgsql as $$
begin
  copy orders to '/var/lib/postgresql/orders.csv' (format csv);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noCopyClientInFunction": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noCopyClientInFunction
```
