# noUnusedVariables

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnusedVariables`

**Sources**: inspired by [`plpgsql_check/unused-variable`](<https://github.com/okbob/plpgsql_check>)

## Description

Variables that a PL/pgSQL function or `DO` block declares but never uses.

No statement assigns the variable and no expression reads it, so it can go: it is often left over from an edit, or a sign that another variable is used where this one was meant.

The rule only reports a variable that certainly isn't used: any name in an expression that may be the variable counts as a use, also where it is a column, a field or a function of the same name, and a name of an `ALIAS FOR` declaration uses the variables it may name. Variables that PL/pgSQL declares itself, like `FOUND`, the variable of an integer `FOR` loop and the record of a `FOR` loop over a cursor aren't reported. A parameter of a cursor, like `k` of `c cursor (k int) for ...`, is reported when nothing reads it: only the cursor's query can, and `OPEN` and a `FOR` loop over the cursor assign it, which isn't a use. A variable that is assigned but never read is reported by `noUnreadVariables`, unused parameters of the function by `noUnusedParameters`.

## Examples

### Invalid

```
create function total(a int, b int) returns int language plpgsql as $$
declare
  result int;
begin
  return a + b;
end
$$;
```

```
code-block.sql:3:3 lint/noUnusedVariables ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The variable result is never used.

    1 │ create function total(a int, b int) returns int language plpgsql as $$
    2 │ declare
  > 3 │   result int;
      │   ^^^^^^
    4 │ begin
    5 │   return a + b;

  i Remove its declaration.
```

### Valid

```
create function total(a int, b int) returns int language plpgsql as $$
declare
  result int;
begin
  result := a + b;
  return result;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnusedVariables": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnusedVariables
```
