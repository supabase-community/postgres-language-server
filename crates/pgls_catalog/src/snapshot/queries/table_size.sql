-- The size of one relation with its indexes and TOAST, see `sizes.rs`. No row if the relation
-- with this oid has another name or doesn't exist. The size waits for a lock for at most $4: it
-- reads the CTE, so that Postgres sets the timeout first. It ends with the transaction.
with lock_timeout as materialized (
  select
    set_config('lock_timeout', $4, true) as value
)
select
  pg_total_relation_size(case when l.value is not null then c.oid end) :: int8 as "bytes!"
from
  pg_class c
  join pg_namespace n on n.oid = c.relnamespace
  cross join lock_timeout l
where
  c.oid = $1 :: int8 :: oid
  and n.nspname = $2
  and c.relname = $3
