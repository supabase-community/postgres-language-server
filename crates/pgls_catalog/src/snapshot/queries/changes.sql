-- What the snapshot depends on, in one row that changes whenever a committed statement changes it, see `changes.rs`.
-- A row's `xmin` is the transaction that wrote it, so the count and the sum of a catalog change with every insert, update and delete.
with
  temporary_relations as materialized (
    select oid from pg_catalog.pg_class where relpersistence = 't'
  ),
  temporary_schemas as materialized (
    select oid from pg_catalog.pg_namespace where nspname ~ '^pg_(toast_)?temp_'
  )
select
  -- the server, by when it started, and the database: the numbers below only mean something within both
  concat(extract(epoch from pg_catalog.pg_postmaster_start_time()), ' ', (select oid from pg_catalog.pg_database where datname = pg_catalog.current_database())) as server,
  -- a standby leaves transactions that are still running out of it, so there it can stay the same after a commit
  case when not pg_catalog.pg_is_in_recovery() then pg_catalog.pg_current_snapshot()::text end as transactions,
  concat_ws(
    ',',
    -- by content, as `truncate` and `refresh materialized view` write rows of `pg_class` that only have another file
    (select concat(count(*), ':', sum(hashtextextended(concat_ws(' ', relname, relnamespace, relkind, relowner, relrowsecurity, relforcerowsecurity, relreplident, relacl::text), oid::int8))) from pg_catalog.pg_class where relpersistence <> 't' and relkind <> 't'),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_attribute where attnum > 0 and attrelid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_attrdef where adrelid not in (select oid from temporary_relations)),
    -- its `pg_depend` and `pg_constraint` rows, which the snapshot reads for the columns, only change with an index
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_index where indrelid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_type where typnamespace not in (select oid from temporary_schemas)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_namespace where oid not in (select oid from temporary_schemas)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_enum),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_proc),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_language),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_description where classoid <> 'pg_catalog.pg_class'::regclass or objoid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_shdescription),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_extension),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_policy where polrelid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_cast),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_operator),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_inherits where inhrelid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_trigger where tgrelid not in (select oid from temporary_relations)),
    (select concat(count(*), ':', sum(xmin::text::int8)) from pg_catalog.pg_auth_members),
    -- only a superuser may read `pg_authid`
    (select concat(count(*), ':', sum(hashtext(r::text)::int8)) from pg_catalog.pg_roles r)
  ) as fingerprint
