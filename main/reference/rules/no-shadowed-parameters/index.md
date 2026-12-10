# noShadowedParameters

**Group** [`style`](<https://pg-language-server.com/main/reference/rules/#style>) · **Since** `Unreleased`  
**Diagnostic** `lint/noShadowedParameters`

**Sources**: inspired by [`plpgsql_check/shadowed-parameter`](<https://github.com/okbob/plpgsql_check>)

## Description

A variable of a PL/pgSQL function that has the name of a parameter of the function.

Where the variable is in scope, the name means the variable, and the parameter can only be read qualified with the function's name, like `add_tax.amount`. Reading or assigning the plain name there is easily meant for the parameter. The variables are those declared in a block, the variable of an integer or cursor `FOR` loop, the arguments of a cursor and the names that `ALIAS FOR` declares. A parameter named `found` is shadowed in the whole body by the variable `FOUND` that PL/pgSQL declares itself, and is reported at the parameter.

## Examples

### Invalid

```
create function add_tax(amount numeric) returns numeric language plpgsql as $$
declare
  amount numeric := 0;
begin
  return amount * 1.2;
end
$$;
```

```
code-block.sql:3:3 lint/noShadowedParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The variable amount shadows the parameter of the same name.

    1 │ create function add_tax(amount numeric) returns numeric language plpgsql as $$
    2 │ declare
  > 3 │   amount numeric := 0;
      │   ^^^^^^
    4 │ begin
    5 │   return amount * 1.2;

  i The parameter is declared here.

  > 1 │ create function add_tax(amount numeric) returns numeric language plpgsql as $$
      │                         ^^^^^^
    2 │ declare
    3 │   amount numeric := 0;

  i Where the variable is in scope, the parameter can only be read qualified with the function's name. Rename the variable.
```

### Valid

```
create function add_tax(amount numeric) returns numeric language plpgsql as $$
declare
  taxed numeric := amount * 1.2;
begin
  return taxed;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noShadowedParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noShadowedParameters
```
