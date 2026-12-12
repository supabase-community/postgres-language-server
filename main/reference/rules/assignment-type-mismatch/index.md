# assignmentTypeMismatch

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `0.27.0`  
**Diagnostic** `lint/assignmentTypeMismatch` · **Postgres error** `42804`, `22P02`

**Sources**: inspired by [`plpgsql_check/assign-cast-no-assign`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/assign-cast-none`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/composite-to-scalar`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/scalar-to-composite`](<https://github.com/okbob/plpgsql_check>)

## Description

An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type.

Postgres raises `42804 datatype_mismatch` for these statements.

In a PL/pgSQL function or `DO` block, a value that has no assignment cast to the type of the variable it is assigned to is converted through its text: the output of its type, then the input of the variable's type ([`transformPLAssignStmt`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783>), [`get_cast_hashentry`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942>)). The rule reports the conversions whose text the input certainly rejects, which fail with `22P02 invalid_text_representation` when they run, for every value but `NULL`, like a `boolean`, a date or a `uuid` assigned to an `int`, a row or an array to a number or a `boolean`, and a number or a date to a row or an array. It checks assignments (`x := value`), the defaults of variables, the variables of `INTO` and of a `FOR` loop over a query, also of a constant `EXECUTE` string, of `FETCH` from a cursor bound to a query, the items of `GET DIAGNOSTICS`, and the values that `RETURN` and `RETURN NEXT` return as a scalar result.

## Examples

### Invalid

```
create table typecheck_assignment (qty integer);
insert into typecheck_assignment values (timestamp '2020-01-01');
```

```
code-block.sql:2:1 lint/assignmentTypeMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Column "qty" is of type integer but expression is of type timestamp without time zone.

    1 │ create table typecheck_assignment (qty integer);
  > 2 │ insert into typecheck_assignment values (timestamp '2020-01-01');
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    3 │ 

  i You will need to rewrite or cast the expression.
```

```
create function typecheck_flag(done boolean) returns int language plpgsql as $$
declare
  n int;
begin
  n := done;
  return n;
end
$$;
```

```
code-block.sql:5:3 lint/assignmentTypeMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Variable n is of type integer but the value is of type boolean.

    3 │   n int;
    4 │ begin
  > 5 │   n := done;
      │   ^^^^^^^^^^
    6 │   return n;
    7 │ end

  i There is no assignment cast from boolean to integer, so PL/pgSQL converts the value through its text, which integer doesn't accept. It fails when it runs.

  i Convert the value explicitly, or change the type of the variable or of the result.
```

### Valid

```
create table typecheck_assignment (qty integer);
insert into typecheck_assignment values (1);
```

```
create function typecheck_flag(done boolean) returns int language plpgsql as $$
declare
  n int;
begin
  n := case when done then 1 else 0 end;
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "assignmentTypeMismatch": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore assignmentTypeMismatch
```
