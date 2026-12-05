# requireReturn

**Group** [`correctness`](../rules.md#correctness) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/requireReturn`

**Sources**: inspired by [`plpgsql_check/missing-return`](https://github.com/okbob/plpgsql_check)

## Description
PL/pgSQL functions whose control can reach the end of the body without a `RETURN`.

When a function gets to the end of its body without returning, Postgres raises `control  reached end of function without RETURN`, and for a trigger function `control reached end  of trigger procedure without RETURN`. Only functions that return `void` or a set, or have
`OUT` parameters, procedures, event triggers and `DO` blocks may end without one: PL/pgSQL
returns there for them ([`plpgsql_compile_callback`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L691)).

The rule reports at the `END` of the body when some path gets there, whatever the values
of the conditions: an `IF` without `ELSE`, a `WHILE` or `FOR` loop, which may run zero
times, an `EXIT` from a labelled block, or an exception handler that doesn't return.

## Examples

### Invalid

```sql
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  elsif a < 0 then
    return -1;
  end if;
end
$$;
```

```sh
code-block.sql:8:1 lint/requireReturn ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Control can reach the end of this function without a RETURN.
  
     6 │     return -1;
     7 │   end if;
   > 8 │ end
       │ ^^^
     9 │ $$;
    10 │ 
  
  i Postgres raises an error when a function ends without a RETURN. Return a value, or raise an exception, on every path.
  

```

### Valid

```sql
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  elsif a < 0 then
    return -1;
  end if;
  return 0;
end
$$;
```

## How to configure
```json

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

```sql
-- pgls-ignore requireReturn
```
