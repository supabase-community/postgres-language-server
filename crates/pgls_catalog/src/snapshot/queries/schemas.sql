select
  n.oid :: int8 as "id!",
  n.nspname as name,
  u.rolname as "owner!",
  obj_description(n.oid, 'pg_namespace') as "comment",

  coalesce((
    select array_agg(grantee::regrole::text)
    from aclexplode(n.nspacl)
    where privilege_type = 'USAGE'
    and grantee::regrole::text <> ''
    and grantee::regrole::text <> '-'
  ), ARRAY[]::text[]) as "allowed_users!",

  coalesce((
    select array_agg(grantee::regrole::text)
    from aclexplode(n.nspacl)
    where privilege_type = 'CREATE'
    and grantee::regrole::text <> ''
    and grantee::regrole::text <> '-'
  ), ARRAY[]::text[]) as "allowed_creators!",

  coalesce(rel_counts.table_count, 0) as "table_count!",
  coalesce(rel_counts.view_count, 0) as "view_count!",
  coalesce(proc_counts.function_count, 0) as "function_count!",

  coalesce(
  (select pg_size_pretty(sum(pg_total_relation_size(c.oid)))
    from pg_class c 
    where c.relnamespace = n.oid and c.relkind in ('r', 'i', 'm')),
  '0 bytes'
) as "total_size!"
from
  pg_namespace n
  join pg_roles u on n.nspowner = u.oid
  -- Count each catalog once, grouped by schema, instead of once per schema.
  left join (
    select
      c.relnamespace,
      count(*) filter (where c.relkind = 'r') as table_count,
      count(*) filter (where c.relkind = 'v') as view_count
    from pg_class c
    where c.relkind in ('r', 'v')
    group by c.relnamespace
  ) rel_counts on rel_counts.relnamespace = n.oid
  left join (
    select p.pronamespace, count(*) as function_count
    from pg_proc p
    group by p.pronamespace
  ) proc_counts on proc_counts.pronamespace = n.oid
where
  (
    pg_has_role(n.nspowner, 'USAGE')
    or has_schema_privilege(n.oid, 'CREATE, USAGE')
  )
  and not pg_catalog.starts_with(n.nspname, 'pg_temp_')
  and not pg_catalog.starts_with(n.nspname, 'pg_toast_temp_');