# noConstantAssignment

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/noConstantAssignment`

**Sources**: inspired by [`plpgsql_check/assign-constant`](<https://github.com/okbob/plpgsql_check>)

## Description

A `CONSTANT` variable passed to an output parameter of a procedure, or opened as a cursor without a name.

`CALL` in PL/pgSQL stores the values of the procedure's `OUT` and `INOUT` parameters in the variables passed for them. A variable declared `CONSTANT` can't change, so PL/pgSQL fails when it runs the `CALL` ([`make_callstmt_target`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2372>)). `OPEN` of a `refcursor` variable that is `NULL` stores the name of the new cursor in it, so it fails the same way for a `CONSTANT` variable without a value ([`exec_stmt_open`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4657>)). Postgres rejects the other assignments to a constant, like `:=` and `INTO`, when it creates the function, but accepts these, so they only show when the statement runs.

The rule needs the procedure, from the database or created earlier in the file, to know which of its parameters are output parameters.

## Examples

### Invalid

```
create procedure double_it(inout x int) language plpgsql as $$
begin
  x := x * 2;
end
$$;

create procedure run() language plpgsql as $$
declare
  base constant int := 21;
begin
  call double_it(base);
end
$$;
```

```
code-block.sql:11:3 lint/noConstantAssignment ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The CALL assigns to the constant base.

     9 │   base constant int := 21;
    10 │ begin
  > 11 │   call double_it(base);
       │   ^^^^^^^^^^^^^^^^^^^^^
    12 │ end
    13 │ $$;

  i It is passed to an output parameter of the procedure, and PL/pgSQL fails when it stores the parameter's value in a CONSTANT variable.

  i Pass a variable that isn't CONSTANT.
```

### Valid

```
create procedure double_it(inout x int) language plpgsql as $$
begin
  x := x * 2;
end
$$;

create procedure run() language plpgsql as $$
declare
  base constant int := 21;
  result int := base;
begin
  call double_it(result);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noConstantAssignment": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noConstantAssignment
```
