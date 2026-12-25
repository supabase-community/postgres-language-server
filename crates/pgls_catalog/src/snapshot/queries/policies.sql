select 
  schemaname as "schema_name!", 
  tablename as "table_name!", 
  policyname as "name!", 
  permissive as "is_permissive!", 
  roles as "role_names!", 
  cmd as "command!"
-- don't select `qual` or `with_check`: `pg_get_expr` locks the policy's table and those its subqueries read, so
-- the load would wait for an open migration on them, or deadlock with it. Postgres doesn't compute them unless selected.
from 
 pg_catalog.pg_policies
-- pg_policies left joins the namespace, skip policies on orphaned tables
where
 schemaname is not null;