# noUnusedParameters

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnusedParameters`

**Sources**: inspired by [`plpgsql_check/unused-parameter`](<https://github.com/okbob/plpgsql_check>)

## Description

Parameters of a PL/pgSQL function or procedure that its body never uses.

No expression reads the parameter and no statement assigns it, so callers pass a value that has no effect: often a sign that another parameter or a variable is used where this one was meant, or a leftover of a changed signature.

The rule only reports a parameter that certainly isn't used: any name in an expression that may be the parameter counts as a use, also where it is a column, a field or a variable of the same name, and so does `$n`. Nothing is reported in a body that reads a name of an `ALIAS FOR` declaration. `OUT` parameters are reported by `noUnassignedOutParameters`. A parameter that a signature requires but the body doesn't need, like one an overload or a caller expects, can be left unnamed.

## Examples

### Invalid

```
create function full_name(first_name text, last_name text) returns text language plpgsql as $$
begin
  return first_name || ' ' || first_name;
end
$$;
```

```
code-block.sql:1:44 lint/noUnusedParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The parameter last_name is never used.

  > 1 │ create function full_name(first_name text, last_name text) returns text language plpgsql as $$
      │                                            ^^^^^^^^^
    2 │ begin
    3 │   return first_name || ' ' || first_name;

  i Remove it, or leave it unnamed if callers must pass it.
```

### Valid

```
create function full_name(first_name text, last_name text) returns text language plpgsql as $$
begin
  return first_name || ' ' || last_name;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnusedParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnusedParameters
```
