-- catalog: none
-- expect_no_diagnostics
-- Without a database, the fields of a row of a type outside pg_catalog aren't known.
create function public.handle_new_profile() returns trigger language plpgsql as $$
declare
  new_row auth.users;
begin
  new_row.id := new.id;
  new_row.login_count := new.email is not null;
  insert into auth.users select new_row.*;
  return new;
end
$$;
