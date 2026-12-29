select
  c.oid :: int8 as "id!",
  nc.nspname as schema,
  c.relname as name,
  c.relkind as table_kind,
  c.relrowsecurity as rls_enabled,
  c.relforcerowsecurity as rls_forced,
  case
    when c.relreplident = 'd' then 'DEFAULT'
    when c.relreplident = 'i' then 'INDEX'
    when c.relreplident = 'f' then 'FULL'
    else 'NOTHING'
  end as "replica_identity!",
  pg_stat_get_live_tuples(c.oid) as "live_rows_estimate!",
  pg_stat_get_dead_tuples(c.oid) as "dead_rows_estimate!",
  -- keep the `?`: `description` is `not null`, and sqlx can miss that the left join makes it
  -- nullable, depending on the plan. every load would then fail with `UnexpectedNullError`
  descr.description as "comment?",
  exists (
    select
      1
    from
      pg_inherits i
    where
      i.inhrelid = c.oid
  ) as "is_inheritance_child!"
from
  pg_namespace nc
  join pg_class c on nc.oid = c.relnamespace
  left join pg_catalog.pg_description descr on descr.objoid = c.oid
  and descr.classoid = 'pg_catalog.pg_class'::regclass
  and descr.objsubid = 0
where
  c.relkind in ('r', 'p', 'v', 'm')
  and not pg_is_other_temp_schema(nc.oid)
  and (
    pg_has_role(c.relowner, 'USAGE')
    or has_table_privilege(
      c.oid,
      'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER'
    )
    or has_any_column_privilege(c.oid, 'SELECT, INSERT, UPDATE, REFERENCES')
  )
