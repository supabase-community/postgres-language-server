# noReraiseOutsideHandler

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noReraiseOutsideHandler`

**Sources**: inspired by [`plpgsql_check/raise-outside-handler`](<https://github.com/okbob/plpgsql_check>)

## Description

`RAISE` without parameters outside an exception handler.

A bare `RAISE;` raises the error that the exception handler around it is handling again. Outside a handler there is no such error, and PL/pgSQL fails when it runs the statement ([`exec_stmt_raise`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3741>)). Postgres accepts the function, so the mistake only shows when the statement runs, often in an error path that is rarely taken.

A statement in the handler's statements counts at any depth, also in a block or loop nested in the handler.

## Examples

### Invalid

```
create function check_positive(a int) returns void language plpgsql as $$
begin
  if a < 0 then
    raise;
  end if;
end
$$;
```

```
code-block.sql:4:5 lint/noReraiseOutsideHandler ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × RAISE without parameters is outside an exception handler.

    2 │ begin
    3 │   if a < 0 then
  > 4 │     raise;
      │     ^^^^^^
    5 │   end if;
    6 │ end

  i It raises the error being handled again, so it fails when it runs here.

  i Move it into an exception handler, or raise an error of its own.
```

### Valid

```
create function safe_divide(a int, b int) returns int language plpgsql as $$
begin
  return a / b;
exception when division_by_zero then
  raise notice 'b is zero';
  raise;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noReraiseOutsideHandler": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noReraiseOutsideHandler
```
