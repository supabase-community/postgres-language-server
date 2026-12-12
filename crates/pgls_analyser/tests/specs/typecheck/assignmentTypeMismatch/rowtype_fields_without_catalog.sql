-- catalog: none
-- expect_no_diagnostics
-- Without a database, a relation the file doesn't create is unknown.
create function touch_user() returns void language plpgsql as $$
declare
  c pg_catalog.pg_class%rowtype;
  u auth.users%rowtype;
begin
  c.relpages := now();
  u.login_count := u.email is not null;
end
$$;
