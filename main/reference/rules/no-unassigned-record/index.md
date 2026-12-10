# noUnassignedRecord

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnassignedRecord` · **Postgres error** `55000`

**Sources**: inspired by [`plpgsql_check/record-not-assigned`](<https://github.com/okbob/plpgsql_check>)

## Description

A `record` variable of a PL/pgSQL function or `DO` block whose fields are used, but that is never assigned.

A variable declared `record` has no fields until a row is assigned to it, by `:=`, `INTO`, `FETCH`, a `FOR` loop or a `CALL`. A record named in a `CALL` may be passed to an output parameter, and isn't reported. Reading or assigning one of its fields before fails with `55000 object_not_in_prerequisite_state`, `record "r" is not assigned yet` ([`instantiate_empty_record_variable`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7810>)). The rule reports records that nothing assigns, so that every use of their fields fails, at their declaration. A variable of a composite type isn't reported: its fields are `NULL` until it is assigned.

## Examples

### Invalid

```
create function last_name() returns text language plpgsql as $$
declare
  r record;
begin
  return r.name;
end
$$;
```

```
code-block.sql:3:3 lint/noUnassignedRecord ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The record r is never assigned, but its fields are used.

    1 │ create function last_name() returns text language plpgsql as $$
    2 │ declare
  > 3 │   r record;
      │   ^
    4 │ begin
    5 │   return r.name;

  i A record has no fields until a row is assigned to it, so PL/pgSQL fails where a field is used.

  i Assign a row to the record before using its fields, or remove it.
```

### Valid

```
create function last_name() returns text language plpgsql as $$
declare
  r record;
begin
  select 'x' as name into r;
  return r.name;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnassignedRecord": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnassignedRecord
```
