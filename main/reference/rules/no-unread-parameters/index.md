# noUnreadParameters

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `Unreleased`  
**Diagnostic** `lint/noUnreadParameters`

**Sources**: inspired by [`plpgsql_check/never-read-parameter`](<https://github.com/okbob/plpgsql_check>)

## Description

Parameters of a PL/pgSQL function or procedure that its body assigns but never reads.

The body overwrites the value that the caller passed before reading it, if it reads it at all, so the argument has no effect: often a sign that the parameter is used as a local variable, or that another one is read where this one was meant.

The rule only reports a parameter that certainly isn't read: any name in an expression that may be the parameter counts as a read, also where it is a column, a field or a variable of the same name, and so does `$n`. Nothing is reported in a body that reads a name of an `ALIAS FOR` declaration. An `INOUT` parameter of a procedure isn't reported: it may only return a value.

## Examples

### Invalid

```
create function next_id(step int) returns int language plpgsql as $$
begin
  step := 1;
  return nextval('ids') + 1;
end
$$;
```

```
code-block.sql:1:25 lint/noUnreadParameters ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The parameter step is assigned but never read.

  > 1 │ create function next_id(step int) returns int language plpgsql as $$
      │                         ^^^^
    2 │ begin
    3 │   step := 1;

  i Read the value that the caller passes, or use a variable of the body instead.
```

### Valid

```
create function next_id(step int) returns int language plpgsql as $$
begin
  step := coalesce(step, 1);
  return nextval('ids') + step;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnreadParameters": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnreadParameters
```
