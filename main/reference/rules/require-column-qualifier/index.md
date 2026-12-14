# requireColumnQualifier

**Group** [`style`](<https://pg-language-server.com/main/reference/rules/#style>) · **Since** `Unreleased`  
**Diagnostic** `lint/requireColumnQualifier`

**Sources**: inspired by [`plpgsql_check/unqualified-column`](<https://github.com/okbob/plpgsql_check>)

## Description

Columns in queries should be qualified with their table.

Without a table name or alias, Postgres looks the column up in every relation of the query, and then in the ones of the queries around it. If another relation gets a column with the same name, the query fails, or a subquery silently refers to the column of the outer query. In the body of a SQL function, a column with the name of a parameter takes its place.

The rule is meant for code where this matters, like functions with `SECURITY DEFINER` and extension scripts, as defence in depth next to qualifying relations, functions, types and operators with their schema.

The rule checks the column references of queries and DML that read from or write to a relation. It does not report:

- queries without relations, like `select 1`
- references to output columns or their positions in `ORDER BY`, `GROUP BY` and `DISTINCT ON`, and the `ORDER BY` of `UNION`, `INTERSECT` and `EXCEPT`
- whole-row references, like `select u from public.users u`
- the parameters of the SQL function the statement is in
- the column lists of `INSERT`, `USING (...)` and `ON CONFLICT (...)`, the targets of `UPDATE ... SET`, and the `WHERE` clauses of `ON CONFLICT (...)` and `COPY FROM`, which can only name columns of one table
- expressions outside queries, like column definitions, defaults, `CHECK` constraints, index expressions, and the expressions and actions of `CREATE POLICY` and `CREATE RULE`

A name of an output column, relation, alias or parameter is still reported where Postgres resolves it to a column, like `u` in `select u from public.t u` if `t` has a column `u`, or `n` in `select u.id as n from public.t u group by n` if `t` has a column `n`: in `GROUP BY`, unlike in `ORDER BY`, the columns of `FROM` take precedence over the output columns. An output column can only be named on its own, so in `order by lower(n)`, `n` is a column. This needs the columns of the relations from the database.

## Examples

### Invalid

```
select relid from pg_catalog.pg_statio_all_tables;
```

```
code-block.sql:1:8 lint/requireColumnQualifier ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! Column relid is not qualified with its table.

  > 1 │ select relid from pg_catalog.pg_statio_all_tables;
      │        ^^^^^
    2 │ 

  i Without a table, the column is looked up in every relation of the query and of the queries around it, so a column with the same name in another relation can take its place.

  i Qualify the column with the name or alias of its table, e.g. t.relid.
```

### Valid

```
select at.relid from pg_catalog.pg_statio_all_tables as at;
select at.relid as id from pg_catalog.pg_statio_all_tables as at order by id;
insert into public.users (id, name) values (1, 'alice') on conflict (id) do nothing;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "requireColumnQualifier": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore requireColumnQualifier
```
