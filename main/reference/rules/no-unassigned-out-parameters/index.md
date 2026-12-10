# noUnassignedOutParameters

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnassignedOutParameters`

**Sources**: inspired by [`plpgsql_check/unmodified-out`](<https://github.com/okbob/plpgsql_check>)

## Description

`OUT` parameters of a PL/pgSQL function or procedure that its body never assigns.

The result has the parameter's initial value: `NULL` for an `OUT` or `TABLE` parameter, the value passed in for an `INOUT` one. That is often a forgotten assignment, or one made to another variable by mistake.

The rule doesn't report a function with `RETURN QUERY`, whose rows don't come from its `OUT` parameters. Every statement that can assign a variable counts, also in code that never runs.

## Examples

### Invalid

```
create function split_name(full_name text, out first_name text, out last_name text)
language plpgsql as $$
begin
  first_name := split_part(full_name, ' ', 1);
end
$$;
```

```
code-block.sql:1:69 lint/noUnassignedOutParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The parameter last_name is never assigned.

  > 1 │ create function split_name(full_name text, out first_name text, out last_name text)
      │                                                                     ^^^^^^^^^
    2 │ language plpgsql as $$
    3 │ begin

  i The result has NULL for it. Assign it, or remove the parameter.
```

### Valid

```
create function split_name(full_name text, out first_name text, out last_name text)
language plpgsql as $$
begin
  first_name := split_part(full_name, ' ', 1);
  last_name := split_part(full_name, ' ', 2);
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnassignedOutParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnassignedOutParameters
```
