# noUnreadVariables

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnreadVariables`

**Sources**: inspired by [`plpgsql_check/never-read-variable`](<https://github.com/okbob/plpgsql_check>)

## Description

Variables of a PL/pgSQL function or `DO` block that are assigned but never read.

The values assigned to the variable, by `:=`, `INTO`, a default value or a loop, are never used, so the work that computes them is wasted: often a sign that the variable was meant to be returned or tested, or that another variable is read in its place.

The rule only reports a variable that certainly isn't read: any name in an expression that may be the variable counts as a read, also where it is a column, a field or a function of the same name, and a name of an `ALIAS FOR` declaration reads the variables it may name. Variables that PL/pgSQL declares itself, like `FOUND`, the variable of an integer `FOR` loop, the record of a `FOR` loop over a cursor and the arguments of a cursor aren't reported. Parameters are reported by `noUnreadParameters`.

## Examples

### Invalid

```
create function archive(id int) returns void language plpgsql as $$
declare
  moved int;
begin
  delete from items where items.id = archive.id;
  get diagnostics moved = row_count;
end
$$;
```

```
code-block.sql:3:3 lint/noUnreadVariables ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The variable moved is assigned but never read.

    1 │ create function archive(id int) returns void language plpgsql as $$
    2 │ declare
  > 3 │   moved int;
      │   ^^^^^
    4 │ begin
    5 │   delete from items where items.id = archive.id;

  i Use its value, or remove the variable and its assignments.
```

### Valid

```
create function archive(id int) returns int language plpgsql as $$
declare
  moved int;
begin
  delete from items where items.id = archive.id;
  get diagnostics moved = row_count;
  return moved;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnreadVariables": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnreadVariables
```
