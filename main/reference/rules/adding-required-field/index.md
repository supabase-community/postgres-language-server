# addingRequiredField

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Migrations only** · **Since** `0.1.0`  
**Diagnostic** `lint/addingRequiredField`

**Sources**: inspired by [`squawk/adding-required-field`](<https://squawkhq.com/docs/adding-required-field>)

## Description

Adding a new column that is NOT NULL and has no default value to an existing table effectively makes it required.

This will fail immediately upon running for any populated table. Furthermore, old application code that is unaware of this column will fail to INSERT to this table.

Make new columns optional initially by omitting the NOT NULL constraint until all existing data and application code has been updated. Once no NULL values are written to or persisted in the database, set it to NOT NULL. Alternatively, if using Postgres version 11 or later, add a DEFAULT value that is not volatile. This allows the column to keep its NOT NULL constraint.

A `PRIMARY KEY` makes its columns NOT NULL too.

Generated, identity and `serial` columns get their values from Postgres, so they are not reported.

## Invalid

alter table test add column count int not null;

## Valid in Postgres \>= 11

alter table test add column count int not null default 0;

## How to configure

```
{
  "linter": {
    "rules": {
      "addingRequiredField": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore addingRequiredField
```
