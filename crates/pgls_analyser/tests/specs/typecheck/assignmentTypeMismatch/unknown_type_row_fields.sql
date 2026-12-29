-- A variable or parameter of a type outside pg_catalog and public whose fields the body assigns,
-- like the auth.users rows that Supabase triggers build, is a row of that type.
create schema auth;
create table auth.users (id uuid primary key, email text, login_count int);
create table public.profiles (id uuid primary key, email text);
create function public.handle_new_profile() returns trigger language plpgsql security definer set search_path = '' as $$
declare
  new_row auth.users;
begin
  new_row.id := new.id;
  new_row.email := new.email;
  -- expect_lint/assignmentTypeMismatch
  new_row.login_count := new.email is not null;
  insert into auth.users select new_row.*;
  return new;
end
$$;
create trigger handle_new_profile after insert on public.profiles for each row execute function public.handle_new_profile();

create function public.touch_user(u auth.users) returns auth.users language plpgsql as $$
declare
  p public.profiles%rowtype;
begin
  -- expect_lint/assignmentTypeMismatch
  u.login_count := u.email is not null;
  p.id := u.id;
  return u;
end
$$;
