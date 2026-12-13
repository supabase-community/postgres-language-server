# noCompositeOutParameter

**Group** [`performance`](<https://pg-language-server.com/main/reference/rules/#performance>) · **Since** `Unreleased`  
**Diagnostic** `lint/noCompositeOutParameter`

**Sources**: inspired by [`plpgsql_check/composite-out-not-single`](<https://github.com/okbob/plpgsql_check>)

## Description

Composite `OUT` parameters of a PL/pgSQL function or procedure with other `OUT` parameters.

A PL/pgSQL function returns its `OUT` parameters as one row. When one of several is itself of a composite type, a caller can't assign the result to its own variables with a simple expression: PL/pgSQL evaluates the call as a query, which is many times slower in a loop. Return the composite value as the only `OUT` parameter, or its fields as parameters of their own.

The rule needs the catalog to tell a composite type: a table's row type, a type created with `CREATE TYPE ... AS (...)`, or a domain over one, which PL/pgSQL compiles as a record too ([`build_datatype`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1974>)).

## Examples

### Invalid

```
create type point2 as (x int, y int);

create function bounds(out lower point2, out count int) language plpgsql as $$
begin
  lower := row(0, 0);
  count := 0;
end
$$;
```

```
code-block.sql:3:28 lint/noCompositeOutParameter ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  i The composite parameter lower is one of several OUT parameters.

    1 │ create type point2 as (x int, y int);
    2 │ 
  > 3 │ create function bounds(out lower point2, out count int) language plpgsql as $$
      │                            ^^^^^
    4 │ begin
    5 │   lower := row(0, 0);

  i Callers can't assign the result with a simple expression, which makes calling the function slow. Make it the only OUT parameter, or return its fields as parameters.
```

### Valid

```
create type point2 as (x int, y int);

create function lower_bound(out lower point2) language plpgsql as $$
begin
  lower := row(0, 0);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noCompositeOutParameter": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noCompositeOutParameter
```
