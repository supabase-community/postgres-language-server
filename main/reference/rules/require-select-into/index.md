# requireSelectInto

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/requireSelectInto`

**Sources**: inspired by [`plpgsql_check/no-destination`](<https://github.com/okbob/plpgsql_check>)

## Description

A query in PL/pgSQL whose rows go nowhere.

A SQL statement of a PL/pgSQL body that returns rows needs `INTO` to keep its first row. Without one, PL/pgSQL fails when it runs the statement ([`exec_stmt_execsql`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4423>)), even when it returns no rows. Postgres accepts the function, so the mistake only shows when the statement runs.

The rule reports a `SELECT`, `VALUES` or `TABLE`, an `INSERT`, `UPDATE`, `DELETE` or `MERGE` with `RETURNING`, an `EXPLAIN` and a `SHOW` without `INTO`. To run a `SELECT` for its side effects, use `PERFORM` instead; to loop over the rows, `FOR ... IN`. Dynamic SQL, like `EXECUTE 'SELECT ...'`, discards the rows without `INTO`, and isn't reported.

## Examples

### Invalid

```
create function refresh_stats() returns void language plpgsql as $$
begin
  select pg_stat_reset();
end
$$;
```

```
code-block.sql:3:3 lint/requireSelectInto ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × The rows of this query go nowhere.

    1 │ create function refresh_stats() returns void language plpgsql as $$
    2 │ begin
  > 3 │   select pg_stat_reset();
      │   ^^^^^^^^^^^^^^^^^^^^^^^
    4 │ end
    5 │ $$;

  i PL/pgSQL fails when it runs a query that returns rows without INTO.

  i Use PERFORM to run it for its side effects, or SELECT ... INTO to keep its first row.
```

### Valid

```
create function refresh_stats() returns void language plpgsql as $$
begin
  perform pg_stat_reset();
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "requireSelectInto": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore requireSelectInto
```
