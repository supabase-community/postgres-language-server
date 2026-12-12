# invalidCallArgument

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/invalidCallArgument` · **Postgres error** `42601`

**Sources**: inspired by [`plpgsql_check/call-out-not-writable`](<https://github.com/okbob/plpgsql_check>)

## Description

A `CALL` in a PL/pgSQL function or `DO` block passes something other than a variable to an output parameter of the procedure.

PL/pgSQL stores the values of the `OUT` and `INOUT` parameters of a procedure in the variables passed for them. An argument that isn't a variable, like a constant or an expression, fails with `42601 syntax_error` when the `CALL` runs ([`make_callstmt_target`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2289>)). So does a variable or a parameter of the function of another type than the parameter, which Postgres converts to the parameter's type, so that it is an expression too ([`transformCallStmt`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L3253>)).

## Examples

### Invalid

```
create procedure typecheck_next_id(inout id int) language plpgsql as $$
begin
  id := id + 1;
end
$$;
do $$
begin
  call typecheck_next_id(1);
end
$$;
```

```
code-block.sql:8:3 lint/invalidCallArgument ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Argument 1 of the CALL is passed to the output parameter id, but it isn't a variable.

     6 │ do $$
     7 │ begin
   > 8 │   call typecheck_next_id(1);
       │   ^^^^^^^^^^^^^^^^^^^^^^^^^^
     9 │ end
    10 │ $$;

  i PL/pgSQL stores the values of output parameters in the variables passed for them. It fails when the CALL runs.

  i Pass a variable.
```

### Valid

```
create procedure typecheck_next_id(inout id int) language plpgsql as $$
begin
  id := id + 1;
end
$$;
do $$
declare
  id int := 1;
begin
  call typecheck_next_id(id);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "invalidCallArgument": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore invalidCallArgument
```
