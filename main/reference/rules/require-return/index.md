# requireReturn

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/requireReturn`

**Sources**: inspired by [`plpgsql_check/missing-return`](<https://github.com/okbob/plpgsql_check>)

## Description

PL/pgSQL functions whose control reaches the end of the body without a `RETURN`.

When a function gets to the end of its body without returning, Postgres raises `control reached end of function without RETURN`, and for a trigger function `control reached end of trigger procedure without RETURN`. Only functions that return `void` or a set, or have `OUT` parameters, procedures, event triggers and `DO` blocks may end without one: PL/pgSQL returns there for them ([`plpgsql_compile_callback`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L691>)).

The rule reports a function when no `RETURN` of its body can be reached, so that every call that doesn't raise an error fails, and when some path reaches the end of the body, whatever the values of the conditions: an `IF` without `ELSE`, unless a condition is `true`, a `WHILE` or `FOR` loop, which may run zero times unless its condition is `true` or its bounds are constants that make it run, an `EXIT` from a labelled block, or an exception handler that doesn't return. Constants are literals and what Postgres certainly folds to one without a catalog, like `NOT false` and `1::int`, but not an operator like `1 + 1`, which can be redefined. A branch whose condition is `false` or `NULL` is never taken. Such a function only fails for the values that take that path, like a trigger function that handles `INSERT` and `UPDATE` but is also fired on `DELETE`. With the option `report` set to `"certain"`, it only reports the functions that always fail.

```
{
  "linter": {
    "rules": {
      "requireReturn": { "level": "warn", "options": { "report": "certain" } }
    }
  }
}
```

## Examples

### Invalid

```
create function touch(item int) returns timestamptz language plpgsql as $$
begin
  update items set updated_at = now() where id = item;
end
$$;
```

```
code-block.sql:2:1 lint/requireReturn ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Control reaches the end of this function without a RETURN.

    1 │ create function touch(item int) returns timestamptz language plpgsql as $$
  > 2 │ begin
      │ ^^^^^
    3 │   update items set updated_at = now() where id = item;
    4 │ end

  i The end of the function's body.

    2 │ begin
    3 │   update items set updated_at = now() where id = item;
  > 4 │ end
      │ ^^^
    5 │ $$;
    6 │ 

  i Postgres raises an error when a function ends without a RETURN. Return a value, or raise an exception, on every path.
```

### Valid

```
create function touch(item int) returns timestamptz language plpgsql as $$
begin
  update items set updated_at = now() where id = item;
  return now();
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "requireReturn": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore requireReturn
```
