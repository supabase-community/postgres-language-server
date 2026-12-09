# noQueryInExpression

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `Unreleased`  
**Diagnostic** `lint/noQueryInExpression`

**Sources**: inspired by [`plpgsql_check/impure-expression`](<https://github.com/okbob/plpgsql_check>)

## Description

An expression of a PL/pgSQL function or `DO` block that is a query, like `x := a from t`.

Postgres parses an expression like a `SELECT` without its keyword, so it accepts a `FROM`, `GROUP BY`, `HAVING` or a `DISTINCT` in it. The expression then is a query: its value is that of the first row, `NULL` if there is none, and it fails with `query returned more than one row` if there are several ([`exec_eval_expr`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5665>)). Such a clause is often a mistake, like a missing `;` that makes the next statement part of the expression: `v := 1` followed by `delete from t where a = 10;` assigns the first row of `select 1 delete from t where a = 10` and deletes nothing.

Write a query as a `SELECT ... INTO` statement, or as a subquery in parentheses, which makes it explicit.

## Examples

### Invalid

```
create function table_count() returns bigint language plpgsql as $$
declare n bigint;
begin
  n := count(*) from pg_class;
  return n;
end
$$;
```

```
code-block.sql:4:3 lint/noQueryInExpression ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! This expression is a query with a FROM clause.

    2 │ declare n bigint;
    3 │ begin
  > 4 │   n := count(*) from pg_class;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^
    5 │   return n;
    6 │ end

  i Its value is that of the first row, NULL without one, and it fails with more than one. Check for a missing `;`, or write the query in parentheses.
```

### Valid

```
create function table_count() returns bigint language plpgsql as $$
declare n bigint;
begin
  n := (select count(*) from pg_class);
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noQueryInExpression": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noQueryInExpression
```
