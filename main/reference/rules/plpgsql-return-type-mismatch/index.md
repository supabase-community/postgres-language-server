# plpgsqlReturnTypeMismatch

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/plpgsqlReturnTypeMismatch` · **Postgres error** `42804`

**Sources**: inspired by [`plpgsql_check/return-composite-mismatch`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/return-query-structure`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/return-next-type`](<https://github.com/okbob/plpgsql_check>)

## Description

A PL/pgSQL function returns a row that doesn't match its declared result.

A function that returns a composite type, like a table's row type, a domain over a composite type or several `OUT` parameters, fails when it returns a value that isn't a row ([`exec_stmt_return`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3197>)), unless the value is `NULL`. A row it returns with `RETURN` or `RETURN NEXT`, and the rows of `RETURN QUERY`, also of `RETURN QUERY EXECUTE` of a constant string, must have the declared columns: as many, and each of exactly the declared type, not one that converts to it ([`build_attrmap_by_position`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/common/attmap.c#L75>)). Otherwise the function fails with `42804 datatype_mismatch` when the statement runs, also for a query that returns no rows. A `RETURN NEXT` of a single variable fails in a function whose rows have several columns ([`exec_stmt_return_next`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3326>)). A variable declared `record` has the type of the row assigned to it, which the rule knows where the assignment comes before the `RETURN` in the same list of statements.

A value returned as a scalar result is converted like an assignment, and checked by `assignmentTypeMismatch`.

## Examples

### Invalid

```
create table typecheck_items (id bigint, name text);
create function typecheck_items_named(prefix text) returns setof typecheck_items language plpgsql as $$
begin
  return query select id, name, 1 from typecheck_items where name like prefix || '%';
end
$$;
```

```
code-block.sql:4:3 lint/plpgsqlReturnTypeMismatch ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The query has 3 columns, but the function returns 2.

    2 │ create function typecheck_items_named(prefix text) returns setof typecheck_items language plpgsql as $$
    3 │ begin
  > 4 │   return query select id, name, 1 from typecheck_items where name like prefix || '%';
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    5 │ end
    6 │ $$;

  i PL/pgSQL matches the columns by position, and each must be of exactly the declared type. It fails when the statement runs.

  i Return the declared columns, and cast those of another type.
```

### Valid

```
create table typecheck_items (id bigint, name text);
create function typecheck_items_named(prefix text) returns setof typecheck_items language plpgsql as $$
begin
  return query select id, name from typecheck_items where name like prefix || '%';
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "plpgsqlReturnTypeMismatch": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore plpgsqlReturnTypeMismatch
```
