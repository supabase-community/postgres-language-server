# banDropTable

**Group** [`destructive`](<https://pg-language-server.com/main/reference/rules/#destructive>) · **Recommended** · **Migrations only** · **Since** `0.1.0`  
**Diagnostic** `lint/banDropTable`

**Sources**: inspired by [`squawk/ban-drop-table`](<https://squawkhq.com/docs/ban-drop-table>)

## Description

Dropping a table may break existing clients.

Update your application code to no longer read or write the table.

Once the table is no longer needed, you can delete it by running the command "DROP TABLE mytable;".

This command will permanently remove the table from the database and all its contents. Be sure to back up the table before deleting it, just in case you need to restore it in the future.

## Examples

```
drop table some_table;
```

```
code-block.sql:1:1 lint/banDropTable ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Dropping a table may break existing clients.

  > 1 │ drop table some_table;
      │ ^^^^^^^^^^^^^^^^^^^^^^
    2 │ 

  i Update your application code to no longer read or write the table, and only then delete the table. Be sure to create a backup.
```

## How to configure

```
{
  "linter": {
    "rules": {
      "banDropTable": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore banDropTable
```
