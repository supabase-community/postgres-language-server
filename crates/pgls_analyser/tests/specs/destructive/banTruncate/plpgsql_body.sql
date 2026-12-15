-- The body of a PL/pgSQL function runs when it is called, not with the migration.
-- expect_no_diagnostics
create function reset_cache() returns void language plpgsql as $$
begin
  truncate cache;
end $$;
