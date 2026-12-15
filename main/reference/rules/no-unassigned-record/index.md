# noUnassignedRecord

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnassignedRecord` · **Postgres error** `55000`

**Sources**: inspired by [`plpgsql_check/record-not-assigned`](<https://github.com/okbob/plpgsql_check>)

## Description

A `record` variable of a PL/pgSQL function or `DO` block whose fields are used before it is assigned.

A variable declared `record` has no fields until a row is assigned to it, by `:=`, `INTO`, `FETCH`, a `FOR` loop or a `CALL`, and loses them when its block starts again ([`exec_stmt_block`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1729>)) and when `NULL` is assigned to it ([`exec_move_row`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6922>)). A record named in a `CALL` may be passed to an output parameter, and isn't reported. Reading or assigning one of its fields before, also in the default of a variable declared after it, which its block assigns after resetting the record, and returning it by `RETURN NEXT` ([`exec_stmt_return_next`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3405>)) fail with `55000 object_not_in_prerequisite_state`, `record "r" is not assigned yet` ([`instantiate_empty_record_variable`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7810>)). The rule reports records that nothing assigns, so that every use of their fields fails, at their declaration, and the statements and defaults that use a record that no statement assigns a row on any path to their first run, see [`PlpgsqlFlow::last_assignment_on_first_visit`](<https://pg-language-server.com/main/reference/rules/pgls_query_ext::plpgsql_flow::PlpgsqlFlow::last_assignment_on_first_visit>), like a read in a loop before the statement of the loop that assigns the record. A record assigned on only some of the paths, like in an `IF` before, or after an `IF` in a loop that the use is in, may be assigned there, and isn't reported. A variable of a composite type isn't reported: its fields are `NULL` until it is assigned.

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

```
create function last_name() returns text language plpgsql as $$
declare
  r record;
begin
  raise notice '%', r.name;
  select 'x' as name into r;
  return r.name;
end
$$;
```

```
code-block.sql:5:3 lint/noUnassignedRecord ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The record r is not assigned yet where its field is used.

    3 │   r record;
    4 │ begin
  > 5 │   raise notice '%', r.name;
      │   ^^^^^^^^^^^^^^^^^^^^^^^^^
    6 │   select 'x' as name into r;
    7 │   return r.name;

  i A record has no fields until a row is assigned to it, and no statement before this one assigns it a row, so PL/pgSQL fails here.

  i Assign a row to the record before using its fields.
```

```
create function names() returns setof record language plpgsql as $$
declare
  r record;
begin
  select 'x' as name into r;
  r := null;
  return next r;
end
$$;
```

```
code-block.sql:7:3 lint/noUnassignedRecord ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The record r is not assigned yet where it is returned.

    5 │   select 'x' as name into r;
    6 │   r := null;
  > 7 │   return next r;
      │   ^^^^^^^^^^^^^^
    8 │ end
    9 │ $$;

  i A record has no fields until a row is assigned to it, and no statement before this one assigns it a row, so PL/pgSQL fails at its RETURN NEXT.

  i Assign a row to the record before returning it.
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
