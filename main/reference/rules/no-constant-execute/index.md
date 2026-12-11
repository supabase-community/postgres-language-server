# noConstantExecute

**Group** [`performance`](<https://pg-language-server.com/main/reference/rules/#performance>) · **Since** `Unreleased`  
**Diagnostic** `lint/noConstantExecute`

**Sources**: inspired by [`plpgsql_check/execute-constant`](<https://github.com/okbob/plpgsql_check>)

## Description

A PL/pgSQL `EXECUTE` of a string constant without parameters, which can be a plain SQL statement.

`EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and `OPEN ... FOR EXECUTE` parse and plan their SQL each time they run ([`exec_stmt_dynexecute`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4440>)), while PL/pgSQL prepares a plain SQL statement once and can reuse its plan ([`exec_prepare_plan`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4173>)). SQL that is a string constant and reads no `$n` parameters is the same every time, so it can be written as a plain statement, which is also checked and type-checked like the rest of the function.

Keep `EXECUTE` where its SQL names a column or a table like a variable of the function, which a plain statement would read as the variable, or where the SQL must be planned again at each run. A `SELECT INTO` isn't reported: as a plain statement, it stores the row in variables instead of creating a table.

## Examples

### Invalid

```
create function clear_queue() returns void language plpgsql as $$
begin
  execute 'delete from queue where done';
end
$$;
```

```
code-block.sql:3:11 lint/noConstantExecute ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! This SQL is a constant, which doesn't need EXECUTE.

    1 │ create function clear_queue() returns void language plpgsql as $$
    2 │ begin
  > 3 │   execute 'delete from queue where done';
      │           ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    4 │ end
    5 │ $$;

  i Write the SQL as a plain statement, which PL/pgSQL plans once.
```

### Valid

```
create function clear_queue() returns void language plpgsql as $$
begin
  delete from queue where done;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noConstantExecute": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noConstantExecute
```
