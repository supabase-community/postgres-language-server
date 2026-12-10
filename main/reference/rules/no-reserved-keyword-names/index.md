# noReservedKeywordNames

**Group** [`style`](<https://pg-language-server.com/main/reference/rules/#style>) · **Since** `Unreleased`  
**Diagnostic** `lint/noReservedKeywordNames`

**Sources**: inspired by [`plpgsql_check/reserved-keyword-param`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/reserved-keyword-variable`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/reserved-keyword-label`](<https://github.com/okbob/plpgsql_check>)

## Description

A parameter, variable, alias or label of a PL/pgSQL function or `DO` block whose name is a reserved keyword of SQL.

PL/pgSQL accepts names like `user`, `order` or `outer` for its variables, the names that `ALIAS FOR` declares and labels, but the SQL statements and expressions of the body read them as the keyword: `user` there is the current user, not the variable, and `order.id` doesn't parse. The name has to be quoted to mean the variable, which is easily forgotten. The keywords are those that can't be the name of a column ([`kwlist.h`](<https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/kwlist.h>)): the reserved ones and those that name types or functions, like `outer` or `left`.

## Examples

### Invalid

```
create function greet() returns text language plpgsql as $$
declare
  user text := 'alice';
begin
  return 'hello ' || user;
end
$$;
```

```
code-block.sql:3:3 lint/noReservedKeywordNames ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The name of the variable user is a reserved keyword.

    1 │ create function greet() returns text language plpgsql as $$
    2 │ declare
  > 3 │   user text := 'alice';
      │   ^^^^
    4 │ begin
    5 │   return 'hello ' || user;

  i SQL reads the name as the keyword unless it is quoted. Choose another name.
```

### Valid

```
create function greet() returns text language plpgsql as $$
declare
  user_name text := 'alice';
begin
  return 'hello ' || user_name;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noReservedKeywordNames": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noReservedKeywordNames
```
