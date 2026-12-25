select
  t.oid :: int8 as "id!",
  t.typtype::text as "typtype!",
  t.typcategory::text as "typcategory!",
  t.typispreferred as "typispreferred!",
  t.typelem::int8 as "typelem!",
  t.typarray::int8 as "typarray!",
  t.typbasetype::int8 as "typbasetype!",
  t.typrelid::int8 as "typrelid!",
  (t.typsubscript = 'array_subscript_handler'::regproc) as "is_array!",
  t.typname as name,
  n.nspname as "schema!",
  format_type (t.oid, null) as "format!",
  coalesce(t_enums.enums, '[]') as enums,
  coalesce(t_attributes.attributes, '[]') as attributes,
  -- keep the `?`: `description` is `not null`, and sqlx can miss that the left join makes it
  -- nullable, depending on the plan. every load would then fail with `UnexpectedNullError`
  descr.description as "comment?"
from
  pg_type t
  -- inner join skips orphaned types whose namespace is gone
  join pg_namespace n on n.oid = t.typnamespace
  left join (
    select
      enumtypid,
      jsonb_agg(
        enumlabel
        order by
          enumsortorder
      ) as enums
    from
      pg_enum
    group by
      enumtypid
  ) as t_enums on t_enums.enumtypid = t.oid
  left join (
    select
      oid,
      jsonb_agg(
        jsonb_build_object('name', a.attname, 'type_id', a.atttypid :: int8)
        order by
          a.attnum asc
      ) as attributes
    from
      pg_class c
      join pg_attribute a on a.attrelid = c.oid
    where
      c.relkind in ('c', 'r', 'p', 'v', 'm', 'f')
      and a.attnum > 0
      and not a.attisdropped
    group by
      c.oid
  ) as t_attributes on t_attributes.oid = t.typrelid
  left join pg_catalog.pg_description descr on descr.objoid = t.oid
  and descr.classoid = 'pg_catalog.pg_type'::regclass
  and descr.objsubid = 0
where
  (
    t.typrelid = 0
    or (
      select
        c.relkind in ('c', 'r', 'p', 'v', 'm', 'f')
      from
        pg_class c
      where
        c.oid = t.typrelid
    )
  );