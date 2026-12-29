-- we need to join tables from the pg_catalog since "TRUNCATE" triggers are
-- not available in the information_schema.trigger table.
select
 t.tgname as "name!",
 c.relname as "table_name!",
 p.proname as "proc_name!",
 proc_ns.nspname as "proc_schema!",
 table_ns.nspname as "table_schema!",
 t.tgtype as "details_bitmask!",
 t.tgoldtable as "old_table?",
 t.tgnewtable as "new_table?"
from
 pg_catalog.pg_trigger t
-- inner joins skip orphaned triggers whose function, table or namespaces are gone
join pg_catalog.pg_proc p on t.tgfoid = p.oid
join pg_catalog.pg_class c on t.tgrelid = c.oid
join pg_catalog.pg_namespace table_ns on c.relnamespace = table_ns.oid
join pg_catalog.pg_namespace proc_ns on p.pronamespace = proc_ns.oid
where
 t.tgisinternal = false and
 t.tgconstraint = 0;
