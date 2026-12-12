# intoTargetMismatch

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/intoTargetMismatch`

**Sources**: inspired by [`plpgsql_check/into-target-count`](<https://github.com/okbob/plpgsql_check>)

## Description

A query of a PL/pgSQL function or `DO` block returns more or fewer columns than the variables it is assigned to.

`SELECT ... INTO a, b` and `FOR a, b IN SELECT ...` assign the columns of each row to the variables in order, and so do `EXECUTE ... INTO a, b` and `FOR a, b IN EXECUTE ...` of a constant string, and `FETCH c INTO a, b` of a cursor `c` bound to a query. PL/pgSQL ignores the columns that have no variable, and sets the variables that have no column to `NULL` ([`exec_move_row_from_fields`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7181>)), so the statement runs, but a column or a variable is likely missing.

A single record variable takes the whole row, and isn't reported.

## Examples

### Invalid

```
create function typecheck_bounds(out lo int, out hi int) language plpgsql as $$
begin
  select 1 into lo, hi;
end
$$;
```

```
code-block.sql:3:3 lint/intoTargetMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The query returns 1 column for 2 variables.

    1 │ create function typecheck_bounds(out lo int, out hi int) language plpgsql as $$
    2 │ begin
  > 3 │   select 1 into lo, hi;
      │   ^^^^^^^^^^^^^^^^^^^^^
    4 │ end
    5 │ $$;

  i PL/pgSQL sets the variables without a column to NULL.

  i Make the query return a column for each variable.
```

### Valid

```
create function typecheck_bounds(out lo int, out hi int) language plpgsql as $$
begin
  select 1, 10 into lo, hi;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "intoTargetMismatch": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore intoTargetMismatch
```
