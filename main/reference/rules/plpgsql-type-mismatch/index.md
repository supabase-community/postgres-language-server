# plpgsqlTypeMismatch

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/plpgsqlTypeMismatch` · **Postgres error** `42804`

**Sources**: inspired by [`plpgsql_check/foreach-not-array`](<https://github.com/okbob/plpgsql_check>)

## Description

A `FOREACH` loop of a PL/pgSQL function or `DO` block over a value that isn't an array, or with a loop variable that doesn't match its `SLICE`.

`FOREACH x IN ARRAY value` fails when it runs if the value isn't an array, and if the loop variable is an array without `SLICE`, or isn't one with `SLICE` ([`exec_stmt_foreach_a`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3008>)). Postgres raises `42804 datatype_mismatch`.

## Examples

### Invalid

```
create function typecheck_sum(items text) returns int language plpgsql as $$
declare
  total int := 0;
  item int;
begin
  foreach item in array items loop
    total := total + item;
  end loop;
  return total;
end
$$;
```

```
code-block.sql:6:3 lint/plpgsqlTypeMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × FOREACH loops over an array, but this value is of type text.

    4 │   item int;
    5 │ begin
  > 6 │   foreach item in array items loop
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    7 │     total := total + item;
    8 │   end loop;

  i Loop over an array, like one that array_agg() or string_to_array() returns.
```

### Valid

```
create function typecheck_sum(items int[]) returns int language plpgsql as $$
declare
  total int := 0;
  item int;
begin
  foreach item in array items loop
    total := total + item;
  end loop;
  return total;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "plpgsqlTypeMismatch": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore plpgsqlTypeMismatch
```
