# noLabeledExpression

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noLabeledExpression`

**Sources**: inspired by [`plpgsql_check/expression-label`](<https://github.com/okbob/plpgsql_check>)

## Description

An expression of a PL/pgSQL function or `DO` block that ends in a word Postgres reads as a label.

Postgres parses an expression like the select list of a `SELECT`, so a word after the expression names its column, like `x` in `v := 10 x`, and PL/pgSQL drops the name. Such a word is usually the remains of an incomplete expression, like the `and` of `IF v = 10 and THEN`, or a typo. Postgres accepts the function, and evaluates the expression without the word.

The rule checks the expressions that are a single expression; an expression that is a query is reported by `noQueryInExpression`.

## Examples

### Invalid

```
create function is_ten(v int) returns bool language plpgsql as $$
begin
  if v = 10 and then
    return true;
  end if;
  return false;
end
$$;
```

```
code-block.sql:3:6 lint/noLabeledExpression ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The word and after this expression is a label.

    1 │ create function is_ten(v int) returns bool language plpgsql as $$
    2 │ begin
  > 3 │   if v = 10 and then
      │      ^^^^^^^^^^
    4 │     return true;
    5 │   end if;

  i This word is the label.

    1 │ create function is_ten(v int) returns bool language plpgsql as $$
    2 │ begin
  > 3 │   if v = 10 and then
      │             ^^^
    4 │     return true;
    5 │   end if;

  i Postgres reads it as the name of the expression's column, which PL/pgSQL drops. Complete the expression, or remove the word.
```

### Valid

```
create function is_ten(v int) returns bool language plpgsql as $$
begin
  if v = 10 then
    return true;
  end if;
  return false;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noLabeledExpression": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noLabeledExpression
```
