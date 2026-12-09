# noStackedDiagnosticsOutsideHandler

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noStackedDiagnosticsOutsideHandler`

**Sources**: inspired by [`plpgsql_check/getdiag-outside-handler`](<https://github.com/okbob/plpgsql_check>)

## Description

`GET STACKED DIAGNOSTICS` outside an exception handler.

`GET STACKED DIAGNOSTICS` reads the error that the exception handler around it is handling, like its `MESSAGE_TEXT` or `PG_EXCEPTION_CONTEXT`. Outside a handler there is no such error, and PL/pgSQL fails when it runs the statement ([`exec_stmt_getdiag`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2420>)). Postgres accepts the function, so the mistake only shows when the statement runs. `GET DIAGNOSTICS`, or `GET CURRENT DIAGNOSTICS`, reads the status of the last command instead, like `ROW_COUNT`.

A statement in the handler's statements counts at any depth, also in a block or loop nested in the handler.

## Examples

### Invalid

```
create function last_error() returns text language plpgsql as $$
declare
  msg text;
begin
  get stacked diagnostics msg = message_text;
  return msg;
end
$$;
```

```
code-block.sql:5:3 lint/noStackedDiagnosticsOutsideHandler ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × GET STACKED DIAGNOSTICS is outside an exception handler.

    3 │   msg text;
    4 │ begin
  > 5 │   get stacked diagnostics msg = message_text;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    6 │   return msg;
    7 │ end

  i It reads the error being handled, so it fails when it runs here.

  i Move it into an exception handler, or use GET DIAGNOSTICS for the status of the last command.
```

### Valid

```
create function try_divide(a int, b int) returns text language plpgsql as $$
declare
  msg text;
begin
  perform a / b;
  return null;
exception when others then
  get stacked diagnostics msg = message_text;
  return msg;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noStackedDiagnosticsOutsideHandler": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noStackedDiagnosticsOutsideHandler
```
