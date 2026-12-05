# noImplicitAssignmentCast

**Group** [`performance`](../rules.md#performance) · **Since** `Unreleased`  
**Diagnostic** `lint/noImplicitAssignmentCast`

**Sources**: inspired by [`plpgsql_check/assign-cast-perf`](https://github.com/okbob/plpgsql_check)

## Description
A value of a PL/pgSQL function or `DO` block that is converted to the type of the variable it is assigned to each time it runs.

PL/pgSQL converts a value whose type differs from the variable's with a cast function,
or through text when there is no assignment cast ([`transformPLAssignStmt`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783),
[`get_cast_hashentry`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942)). The conversion runs on every assignment, in a loop on every
iteration, where a variable of the value's type, or a value of the variable's type, needs
none. The rule checks assignments (`x := value`), the defaults of variables, the
variables of `INTO` and of a `FOR` loop over a query, and the values that `RETURN` and
`RETURN NEXT` return as a scalar result.

Values whose type is binary coercible to the variable's, like `varchar` to `text`, need
no conversion, and the cast of a constant assigned to a variable, like `x numeric := 1`,
is computed once. Neither is reported. The value of a `RETURN` or `RETURN NEXT` is cast to
the result type each time, a constant too. A conversion through text that certainly fails is reported by
`assignmentTypeMismatch`. The rule needs the types of a database connection, so it reports
nothing without one.

## Examples

### Invalid

`count(*)` returns a `bigint`, which is cast to `int` each time:

```sql
create function performance_count() returns int language plpgsql as $$
declare
  n int;
begin
  select count(*) into n from pg_class;
  return n;
end
$$;
```

```sh
```

### Valid

```sql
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
```json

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

```sql
-- pgls-ignore noImplicitAssignmentCast
```
