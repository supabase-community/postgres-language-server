# noUnsafeDynamicSql

**Group** [`security`](<https://pg-language-server.com/main/reference/rules/#security>) · **Since** `Unreleased`  
**Diagnostic** `lint/noUnsafeDynamicSql`

**Sources**: inspired by [`plpgsql_check/sql-injection`](<https://github.com/okbob/plpgsql_check>)

## Description

A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it.

`EXECUTE`, `FOR ... IN EXECUTE`, `OPEN ... FOR EXECUTE` and `RETURN QUERY EXECUTE` run the string they get as SQL. A string parameter, like one of type `text`, `varchar`, `char(n)`, `name`, `citext` or a domain over one of them, that is concatenated into it with `||` becomes SQL too: a caller who passes `users; drop table users` runs their own statement, in a `SECURITY DEFINER` function with the privileges of its owner. Quote the value with `quote_ident` for a name and `quote_literal` or `quote_nullable` for a value, use `format` with `%I` or `%L`, or better, pass a value with `USING`.

The rule reports a parameter or variable that is an operand of the `||` operators that build the query, an argument that `format` inserts with `%s`, or the whole query, also through `upper`, `lower`, `concat`, `concat_ws`, `COALESCE`, `GREATEST`, `LEAST`, the results of `CASE`, `NULLIF`, `COLLATE` and casts to a string type, when its value there is certainly unquoted: like plpgsql\_check, the caller's value of a parameter, a value from the database, assigned by `INTO`, `FETCH`, `GET DIAGNOSTICS` or a loop over a query, or a value built from one of these. The target of `SELECT ... INTO` holds the value that the `SELECT` gives it, so that of `SELECT quote_ident(name) INTO n FROM t` is safe.

It follows the last value assigned to a variable before the statement on every path, or else all the values assigned to it, and reports nothing if any of them may be safe or isn't known, like the result of a function of the schema. The `USING` values aren't SQL and are never reported.

## Examples

### Invalid

```
create function app.count_rows(tab text) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from ' || tab into n;
  return n;
end
$$;
```

```
code-block.sql:4:38 lint/noUnsafeDynamicSql ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Parameter tab is concatenated into dynamic SQL without quoting.

    2 │ declare n bigint;
    3 │ begin
  > 4 │   execute 'select count(*) from ' || tab into n;
      │                                      ^^^
    5 │   return n;
    6 │ end

  i This statement runs the string as SQL, so a caller can pass SQL in the parameter.

    2 │ declare n bigint;
    3 │ begin
  > 4 │   execute 'select count(*) from ' || tab into n;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    5 │   return n;
    6 │ end

  i Quote it with quote_ident for a name or quote_literal for a value, or pass a value with USING.
```

### Valid

```
create function app.count_rows(tab text) returns bigint language plpgsql as $$
declare n bigint;
begin
  execute 'select count(*) from ' || quote_ident(tab) into n;
  return n;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnsafeDynamicSql": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnsafeDynamicSql
```
