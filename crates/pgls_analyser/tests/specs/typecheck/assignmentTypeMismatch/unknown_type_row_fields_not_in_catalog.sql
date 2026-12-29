-- expect_no_diagnostics
-- A row of a type that the catalog doesn't know: Postgres accepts the function if the type exists.
create table public.profiles (id uuid primary key, email text);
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
create trigger handle_new_profile after insert on public.profiles for each row execute function public.handle_new_profile();
