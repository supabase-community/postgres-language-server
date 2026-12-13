# unknownColumn

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `0.27.0`  
**Diagnostic** `lint/unknownColumn` · **Postgres error** `42703`

**Sources**: inspired by [`plpgsql_check/record-no-field`](<https://github.com/okbob/plpgsql_check>)

## Description

A column does not exist on the relation or record it is taken from.

Columns are resolved against the relations in scope: tables, views, subqueries, CTEs, functions in `FROM`, and the parameters of SQL functions. In a PL/pgSQL function, a field of a parameter or variable of a composite type, a domain over one, or of a `%ROWTYPE` variable, that a statement reads or assigns, like `v.x := 1`, fails when the statement runs: `record "v" has no field "x"`, and so does a field of `NEW` or `OLD` in a trigger function that the table of its triggers doesn't have, where all of them are on one table and fire for each row. The fields of `record` variables aren't checked.

Postgres raises `42703 undefined_column` for these statements.

## Examples

### Invalid

```
create table users (id int8, name text);
select email from users;
```

```
code-block.sql:2:8 lint/unknownColumn ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Column email does not exist.

    1 │ create table users (id int8, name text);
  > 2 │ select email from users;
      │        ^^^^^
    3 │ 
```

### Valid

```
create table users (id int8, name text);
select name from users;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "unknownColumn": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore unknownColumn
```
