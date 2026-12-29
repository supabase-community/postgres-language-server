# preferAssignment

**Group** [`performance`](<https://pg-language-server.com/main/reference/rules/#performance>) · **Since** `Unreleased`  
**Diagnostic** `lint/preferAssignment`

**Sources**: inspired by [`plpgsql_check/select-into-assign`](<https://github.com/okbob/plpgsql_check>)

## Description

`SELECT expr INTO variable` without a `FROM` in a PL/pgSQL function or `DO` block, where an assignment `variable := expr` does the same.

PL/pgSQL runs a `SELECT ... INTO` as a query through SPI, while it evaluates the value of a simple assignment directly ([`exec_eval_simple_expr`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6019>)), which is much faster. The rule reports a `SELECT` of a single expression without any clause into a single variable.

Unlike `SELECT ... INTO`, an assignment doesn't set `FOUND` and `ROW_COUNT`: keep the `SELECT` where the code after it reads them. Expressions that call a function that returns a set, like `unnest`, are not reported: the `SELECT` takes the first row, while an assignment fails if there are several. Without a database, the rule only knows this of the built-in functions.

## Examples

### Invalid

```
create function twice(a int) returns int language plpgsql as $$
declare result int;
begin
  select a * 2 into result;
  return result;
end
$$;
```

```
code-block.sql:4:3 lint/preferAssignment ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! This SELECT INTO runs a query to assign result.

    2 │ declare result int;
    3 │ begin
  > 4 │   select a * 2 into result;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^
    5 │   return result;
    6 │ end

  i An assignment `variable := expression` evaluates the expression without a query, unless the code after it reads FOUND.
```

### Valid

```
create function twice(a int) returns int language plpgsql as $$
declare result int;
begin
  result := a * 2;
  return result;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "preferAssignment": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore preferAssignment
```
