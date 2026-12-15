-- The size of the tables, indexes and materialized views of one schema, see `sizes.rs`. No row if
-- the schema with this oid has another name or doesn't exist; null if it has more than $3 of them.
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
          pg_size_pretty(sum(pg_total_relation_size(c.oid)))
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
where
  n.oid = $1 :: int8 :: oid
  and n.nspname = $2
