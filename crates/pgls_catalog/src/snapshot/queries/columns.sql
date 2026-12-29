with
  available_tables as (
    select
      c.relname as table_name,
      c.oid as table_oid,
      c.relkind as class_kind,
      n.nspname as schema_name
    from
      pg_catalog.pg_class c
      join pg_catalog.pg_namespace n on n.oid = c.relnamespace
    where
      -- r: normal tables
      -- v: views
      -- m: materialized views
      -- f: foreign tables
      -- p: partitioned tables
      c.relkind in ('r', 'v', 'm', 'f', 'p')
  ),
  available_indexes as (
    select
      keys.attnum,
      bool_or(ix.indisprimary) as is_primary,
      -- a column is only unique by itself if it's the only key of an index of all rows
      bool_or(ix.indisunique and ix.indnkeyatts = 1 and ix.indpred is null) as is_unique,
      ix.indrelid as table_oid
    from
      pg_catalog.pg_class c
      join pg_catalog.pg_index ix on c.oid = ix.indexrelid
      cross join lateral unnest (ix.indkey) with ordinality as keys (attnum, position)
    where
      -- i: indexes, I: partitioned indexes, whose table is a partitioned table
      c.relkind in ('i', 'I')
      -- the columns of `include` follow the keys
      and keys.position <= ix.indnkeyatts
    group by ix.indrelid, keys.attnum
  )
select
  atts.attname as name,
  atts.attnum as number,
  ts.table_name,
  ts.table_oid :: int8 as "table_oid!",
  ts.class_kind :: char as "class_kind!",
  ts.schema_name,
  atts.atttypid :: int8 as "type_id!",
  tps.typname as "type_name",
  not atts.attnotnull as "is_nullable!",
  nullif(
    information_schema._pg_char_max_length (atts.atttypid, atts.atttypmod),
    -1
  ) as varchar_length,
  -- with a relation, `pg_get_expr` locks the table and waits for an open migration on it. without one, it
  -- opens no table and only fails if the expression contains a column:
  -- https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/ruleutils.c#L2748-L2772
  -- only a generated column's can, `cookDefault` rejects columns in an ordinary default:
  -- https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/heap.c#L3357
  pg_get_expr (
    def.adbin,
    case when atts.attgenerated = '' then 0 else def.adrelid end
  ) as default_expr,
  atts.attgenerated :: text as "generated!",
  atts.attidentity :: text as "identity!",
  coalesce(ix.is_primary, false) as "is_primary_key!",
  coalesce(ix.is_unique, false) as "is_unique!",
  -- keep the `?`: `description` is `not null`, and sqlx can miss that the left join makes it
  -- nullable, depending on the plan. every load would then fail with `UnexpectedNullError`
  descr.description as "comment?"
from
  pg_catalog.pg_attribute atts
  join available_tables ts on atts.attrelid = ts.table_oid
  left join available_indexes ix on atts.attrelid = ix.table_oid
  and atts.attnum = ix.attnum
  left join pg_catalog.pg_attrdef def on atts.attrelid = def.adrelid
  and atts.attnum = def.adnum
  left join pg_catalog.pg_type tps on atts.atttypid = tps.oid
  left join pg_catalog.pg_description descr on descr.objoid = atts.attrelid
  and descr.classoid = 'pg_catalog.pg_class'::regclass
  and descr.objsubid = atts.attnum
where
  -- system columns, such as `cmax` or `tableoid`, have negative `attnum`s
  atts.attnum >= 0 and atts.atttypid is not null and tps.oid is not null
order by
  schema_name desc,
  table_name,
  atts.attnum;