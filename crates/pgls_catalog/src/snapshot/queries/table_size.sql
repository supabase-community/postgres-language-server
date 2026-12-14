-- The size of one relation with its indexes and TOAST, see `sizes.rs`. No row if the relation
-- with this oid has another name or doesn't exist.
select
  pg_total_relation_size(c.oid) :: int8 as "bytes!"
from
  pg_class c
  join pg_namespace n on n.oid = c.relnamespace
where
  c.oid = $1 :: int8 :: oid
  and n.nspname = $2
  and c.relname = $3
