# noRefcursorName

**Group** [`style`](<https://pg-language-server.com/main/reference/rules/#style>) · **Since** `Unreleased`  
**Diagnostic** `lint/noRefcursorName`

**Sources**: inspired by [`plpgsql_check/refcursor-name`](<https://github.com/okbob/plpgsql_check>)

## Description

A cursor name given as a string in a PL/pgSQL function or `DO` block, like `curs := 'mycursor'`.

The value of a `refcursor` variable is the name of the cursor that `OPEN` opens. When it is `NULL`, `OPEN` gives the cursor a unique name; a fixed name fails with `cursor "..." already in use` while a cursor of that name is open, like when the function is called twice in a transaction. Pass the `refcursor` variable to the caller instead of agreeing on a name.

The rule reports a string or other constant, also cast, that is assigned to a `refcursor` variable, is its default, or is returned by a function returning `refcursor`.

## Examples

### Invalid

```
create function open_classes() returns refcursor language plpgsql as $$
declare curs refcursor;
begin
  curs := 'classes';
  open curs for select relname from pg_class;
  return curs;
end
$$;
```

```
code-block.sql:4:3 lint/noRefcursorName ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! This sets the name of a cursor to a constant.

    2 │ declare curs refcursor;
    3 │ begin
  > 4 │   curs := 'classes';
      │   ^^^^^^^^^^^^^^^^^
    5 │   open curs for select relname from pg_class;
    6 │   return curs;

  i Leave the refcursor variable NULL, so that OPEN gives the cursor a unique name, and return or pass the variable itself.
```

### Valid

```
create function open_classes() returns refcursor language plpgsql as $$
declare curs refcursor;
begin
  open curs for select relname from pg_class;
  return curs;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noRefcursorName": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noRefcursorName
```
