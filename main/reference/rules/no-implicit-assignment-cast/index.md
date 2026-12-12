# noImplicitAssignmentCast

**Group** [`performance`](<https://pg-language-server.com/main/reference/rules/#performance>) · **Since** `Unreleased`  
**Diagnostic** `lint/noImplicitAssignmentCast`

**Sources**: inspired by [`plpgsql_check/assign-cast-perf`](<https://github.com/okbob/plpgsql_check>)

## Description

A value of a PL/pgSQL function or `DO` block that is converted to the type of the variable it is assigned to each time it runs.

PL/pgSQL converts a value whose type differs from the variable's with a cast function, or through text when there is no assignment cast ([`transformPLAssignStmt`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783>), [`get_cast_hashentry`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942>)). The conversion runs on every assignment, in a loop on every iteration, where a variable of the value's type, or a value of the variable's type, needs none. The rule checks assignments (`x := value`), the defaults of variables, the variables of `INTO` and of a `FOR` loop over a query, also of a constant `EXECUTE` string, of `FETCH` from a cursor bound to a query, the items of `GET DIAGNOSTICS`, like `ROW_COUNT`, a `bigint`, and the values that `RETURN` and `RETURN NEXT` return as a scalar result.

Values whose type is binary coercible to the variable's, like `varchar` to `text`, need no conversion, and the cast of a constant assigned to a variable, like `x numeric := 1`, is computed once. Neither is reported. The value of a `RETURN` or `RETURN NEXT` is cast to the result type each time, a constant too. A conversion through text that certainly fails is reported by `assignmentTypeMismatch`. The rule needs the types of a database, so it reports nothing without a connection.

## Examples

### Invalid

`count(*)` returns a `bigint`, which is cast to `int` each time:

```
create function performance_count() returns int language plpgsql as $$
declare
  n int;
begin
  select count(*) into n from pg_class;
  return n;
end
$$;
```

```
code-block.sql:5:3 lint/noImplicitAssignmentCast ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Variable n is of type integer but the value is of type bigint.

    3 │   n int;
    4 │ begin
  > 5 │   select count(*) into n from pg_class;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    6 │   return n;
    7 │ end

  i PL/pgSQL casts the value from bigint to integer each time.

  i Give the variable the type of the value, or compute the value in the type of the variable.
```

### Valid

```
create function performance_count() returns bigint language plpgsql as $$
declare
  n bigint;
begin
  select count(*) into n from pg_class;
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noImplicitAssignmentCast": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noImplicitAssignmentCast
```
