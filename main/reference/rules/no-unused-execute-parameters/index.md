# noUnusedExecuteParameters

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `Unreleased`  
**Diagnostic** `lint/noUnusedExecuteParameters`

**Sources**: inspired by [`plpgsql_check/execute-unused-using`](<https://github.com/okbob/plpgsql_check>)

## Description

A value of the `USING` clause of a PL/pgSQL `EXECUTE` that its SQL never reads.

The SQL of `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and `OPEN ... FOR EXECUTE` reads the values of the `USING` clause as `$1`, `$2` and so on. Postgres ignores a value that the SQL doesn't read, which is often a forgotten `$n` or one with the wrong number.

The rule checks SQL that is a string constant, whose parameters are certain before it runs. A string built at run time, like a concatenation or a call of `format()`, isn't checked.

## Examples

### Invalid

```
create function count_between(since date, until date) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from orders where created_at >= $1' into n using since, until;
  return n;
end
$$;
```

```
code-block.sql:4:84 lint/noUnusedExecuteParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The SQL never reads this value, $2.

    2 │ declare n bigint;
    3 │ begin
  > 4 │   execute 'select count(*) from orders where created_at >= $1' into n using since, until;
      │                                                                                    ^^^^^
    5 │   return n;
    6 │ end

  i Read it in the SQL as $2, or remove it from the USING clause.
```

### Valid

```
create function count_between(since date, until date) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from orders where created_at between $1 and $2'
    into n using since, until;
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnusedExecuteParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnusedExecuteParameters
```
