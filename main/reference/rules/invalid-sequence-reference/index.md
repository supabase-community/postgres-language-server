# invalidSequenceReference

**Group** [`typecheck`](<https://pg-language-server.com/main/reference/rules/#typecheck>) · **Recommended** · **Needs a database connection** · **Since** `Unreleased`  
**Diagnostic** `lint/invalidSequenceReference`

**Sources**: inspired by [`plpgsql_check/not-a-sequence`](<https://github.com/okbob/plpgsql_check>)

## Description

`nextval`, `currval` or `setval` of a relation that isn't a sequence.

The sequence functions take the sequence as a `regclass`, usually a string like `nextval('orders_id_seq')`. Postgres looks the name up when it parses the call, so any relation is accepted, and fails only when the call runs and opens the relation as a sequence ([`sequence_open`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/sequence/sequence.c#L37>)): often a table named instead of its sequence.

The rule checks the calls of the built-in functions with a constant name, in any statement and in function bodies. The name may be cast to `text` or `varchar`, which Postgres converts to `regclass` when the call runs ([`text_regclass`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/regproc.c#L1774>)). A name that isn't certainly a table, a view, a materialized view, a foreign table, an index or a composite type isn't reported.

## Examples

### Invalid

```
create table orders (id int8 primary key, total numeric);
insert into orders values (nextval('orders'), 10);
```

```
code-block.sql:2:36 lint/invalidSequenceReference ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × orders is a table, not a sequence.

    1 │ create table orders (id int8 primary key, total numeric);
  > 2 │ insert into orders values (nextval('orders'), 10);
      │                                    ^^^^^^^^
    3 │ 

  i nextval fails when it runs, because it can only open a sequence.

  i Name the sequence, like the one that pg_get_serial_sequence returns for an identity or serial column.
```

### Valid

```
create sequence orders_id_seq;
create table orders (id int8 primary key, total numeric);
insert into orders values (nextval('orders_id_seq'), 10);
```

## How to configure

```
{
  "linter": {
    "rules": {
      "invalidSequenceReference": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore invalidSequenceReference
```
