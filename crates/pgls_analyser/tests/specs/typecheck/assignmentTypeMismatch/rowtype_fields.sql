-- Fields of variables of a table's %ROWTYPE have the types of the columns, like those of
-- variables of its row type.
create schema auth;
create table auth.users (id uuid primary key, email text, login_count int);
create table items (id int, label text);

create function touch_user(user_id uuid) returns void language plpgsql as $$
declare
  u auth.users%rowtype;
  i items%rowtype;
begin
  select * into u from auth.users where id = user_id;
  u.email := lower(u.email);
  -- expect_lint/assignmentTypeMismatch
  u.login_count := u.email is not null;
  i.label := u.email;
  -- expect_lint/assignmentTypeMismatch
  i.id := now();
end
$$;
