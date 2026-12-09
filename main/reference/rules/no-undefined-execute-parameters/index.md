# noUndefinedExecuteParameters

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUndefinedExecuteParameters`

**Sources**: inspired by [`plpgsql_check/execute-missing-param`](<https://github.com/okbob/plpgsql_check>)

## Description

A `$n` in the SQL of a PL/pgSQL `EXECUTE` that its `USING` clause passes no value for.

The SQL of `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and `OPEN ... FOR EXECUTE` reads the values of the `USING` clause as `$1`, `$2` and so on. Postgres fails the statement when it runs if the SQL reads a `$n` beyond them ([`paramlist_param_ref`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/nodes/params.c#L140>), [`transformParamRef`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L901>)); the variables of the function aren't visible to it.

The rule checks SQL that is a string constant, whose parameters are certain before it runs. A string built at run time, like a concatenation or a call of `format()`, isn't checked.

## Examples

### Invalid

```
create function count_since(since date) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from orders where created_at >= $1' into n;
  return n;
end
$$;
```

```
code-block.sql:4:11 lint/noUndefinedExecuteParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The SQL reads the parameter $1, which has no value.

    2 │ declare n bigint;
    3 │ begin
  > 4 │   execute 'select count(*) from orders where created_at >= $1' into n;
      │           ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    5 │   return n;
    6 │ end

  i The statement has no USING clause.

  i Pass the value in the USING clause, or fix the number of the parameter.
```

### Valid

```
create function count_since(since date) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from orders where created_at >= $1' into n using since;
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUndefinedExecuteParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUndefinedExecuteParameters
```
