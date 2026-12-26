-- The size of the tables, indexes and materialized views of one schema, see `sizes.rs`. No row if
-- the schema with this oid has another name or doesn't exist; null if it has more than $3 of them.
-- Each size waits for a lock for at most $4, see `table_size.sql`.
with lock_timeout as materialized (
  select
    set_config('lock_timeout', $4, true) as value
)
select
  case
    when (
      select
        count(*)
      from
        pg_class c
      where
        c.relnamespace = n.oid
        and c.relkind in ('r', 'i', 'm')
    ) <= $3 then coalesce(
      (
        select
          pg_size_pretty(sum(
            pg_total_relation_size(case when l.value is not null then c.oid end)
          ))
        from
          pg_class c
        where
          c.relnamespace = n.oid
          and c.relkind in ('r', 'i', 'm')
      ),
      '0 bytes'
    )
  end as "size"
from
  pg_namespace n
  cross join lock_timeout l
where
  n.oid = $1 :: int8 :: oid
  and n.nspname = $2
