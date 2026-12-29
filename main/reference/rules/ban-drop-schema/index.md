# banDropSchema

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Recommended** · **Migrations only** · **Since** `0.25.0`  
**Diagnostic** `lint/banDropSchema`

**Sources**: inspired by [`pgfence/drop-schema`](<https://github.com/flvmnt/pgfence>)

## Description

Dropping a schema may break existing clients, and with `CASCADE` removes all objects in it.

`DROP SCHEMA ... CASCADE` removes the schema with everything it contains, which can cause significant data loss and break dependent applications. Without `CASCADE`, Postgres only drops an empty schema, but clients that name it, e.g. in their `search_path`, may still break.

## Examples

### Invalid

```
drop schema my_schema;
```

```
code-block.sql:1:1 lint/banDropSchema ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Dropping a schema may break existing clients.

  > 1 │ drop schema my_schema;
      │ ^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i Remove objects individually instead, or ensure all dependent applications have been updated.
```

### Valid

```
select 1;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "banDropSchema": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore banDropSchema
```
