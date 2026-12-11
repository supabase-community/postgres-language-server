# noShadowedVariables

**Group** [`style`](<https://pg-language-server.com/main/reference/rules/#style>) · **Since** `Unreleased`  
**Diagnostic** `lint/noShadowedVariables`

**Sources**: inspired by [`plpgsql_check/shadowed-variable`](<https://github.com/okbob/plpgsql_check>)

## Description

A variable of a PL/pgSQL function or `DO` block that has the name of a variable of an enclosing block.

Where the inner variable is in scope, the name means it, and the outer variable can only be read qualified with the label of its block, like `outer.total`. Reading or assigning the plain name there is easily meant for the outer one. The variables are those declared in a block, the variable of an integer or cursor `FOR` loop, the arguments of a cursor and the names that `ALIAS FOR` declares; the shadowed ones also include those PL/pgSQL declares itself, like `FOUND` and the `SQLERRM` of an exception handler, and for an alias, the aliases of enclosing blocks. Postgres warns about the same declarations with `plpgsql.extra_warnings = 'shadowed_variables'` ([`decl_varname`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L713>)). Parameters are reported by `noShadowedParameters`.

## Examples

### Invalid

```
create function count_items() returns int language plpgsql as $$
declare
  total int := 0;
begin
  declare
    total int := 1;
  begin
    total := total + 1;
  end;
  return total;
end
$$;
```

```
code-block.sql:6:5 lint/noShadowedVariables ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The variable total shadows a variable of an enclosing block.

    4 │ begin
    5 │   declare
  > 6 │     total int := 1;
      │     ^^^^^
    7 │   begin
    8 │     total := total + 1;

  i The shadowed variable is declared here.

    1 │ create function count_items() returns int language plpgsql as $$
    2 │ declare
  > 3 │   total int := 0;
      │   ^^^^^
    4 │ begin
    5 │   declare

  i Where the variable is in scope, the outer one can only be read qualified with the label of its block. Rename the variable.
```

### Valid

```
create function count_items() returns int language plpgsql as $$
declare
  total int := 0;
begin
  declare
    step int := 1;
  begin
    total := total + step;
  end;
  return total;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noShadowedVariables": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noShadowedVariables
```
