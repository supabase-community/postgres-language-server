# noMultiColumnExpression

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noMultiColumnExpression`

**Sources**: inspired by [`plpgsql_check/expr-column-count`](<https://github.com/okbob/plpgsql_check>)

## Description

An expression of a PL/pgSQL function or `DO` block that returns several columns, like `x := 1, 2`.

Postgres parses an expression like the select list of a `SELECT`, so it accepts a list of several expressions when the function is created. When the expression runs, PL/pgSQL fails: an assignment with `assignment source returned 2 columns` ([`transformPLAssignStmt`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2853>)), and any other expression, like a condition or a `RETURN`, with `query returned 2 columns` ([`exec_eval_expr`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5703>)).

Each argument of a cursor, like `1` and `2` of `OPEN c(1, 2)`, is an expression of its own. An expression with a `*`, like `r.*`, isn't reported: it can return a single column.

## Examples

### Invalid

```
create function f() returns void language plpgsql as $$
declare a int; b int;
begin
  a := 1, 2;
end
$$;
```

```
code-block.sql:4:3 lint/noMultiColumnExpression ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × This expression returns 2 columns, but PL/pgSQL takes one.

    2 │ declare a int; b int;
    3 │ begin
  > 4 │   a := 1, 2;
      │   ^^^^^^^^^
    5 │ end
    6 │ $$;

  i It fails when it runs. Use one expression, a row constructor like `(a, b)`, or a statement for each value.
```

### Valid

```
create function f() returns void language plpgsql as $$
declare a int; b int;
begin
  a := 1;
  b := 2;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noMultiColumnExpression": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noMultiColumnExpression
```
