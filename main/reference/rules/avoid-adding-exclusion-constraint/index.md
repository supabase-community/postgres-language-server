# avoidAddingExclusionConstraint

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Recommended** · **Migrations only** · **Since** `0.25.0`  
**Diagnostic** `lint/avoidAddingExclusionConstraint`

**Sources**: inspired by [`pgfence/add-constraint-exclude`](<https://github.com/flvmnt/pgfence>)

## Description

Adding an exclusion constraint acquires an `ACCESS EXCLUSIVE` lock.

Exclusion constraints require a full table scan to validate and block all reads and writes while held. Unlike other constraints, there is no concurrent alternative. Use `SET lock_timeout` to limit the impact on concurrent operations.

Exclusion constraints in `CREATE TABLE` are not reported: the new table is empty, and no other session can use it before the transaction commits.

## Examples

### Invalid

```
alter table my_table add constraint my_excl exclude using gist (col with &&);
```

```
code-block.sql:1:1 lint/avoidAddingExclusionConstraint ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Adding an exclusion constraint acquires an ACCESS EXCLUSIVE lock.

  > 1 │ alter table my_table add constraint my_excl exclude using gist (col with &&);
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i There is no concurrent alternative for exclusion constraints. Use SET lock_timeout to limit the impact on concurrent operations.
```

### Valid

```
alter table my_table add constraint my_check check (col > 0) not valid;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "avoidAddingExclusionConstraint": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore avoidAddingExclusionConstraint
```
