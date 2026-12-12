-- expect_no_diagnostics
-- A %ROWTYPE of a relation that the catalog doesn't know: Postgres accepts the function if the
-- relation exists.
create function touch_user() returns void language plpgsql as $$
declare
  u auth.users%rowtype;
  i items%rowtype;
begin
  u.login_count := u.email is not null;
  i.id := now();
end
$$;
