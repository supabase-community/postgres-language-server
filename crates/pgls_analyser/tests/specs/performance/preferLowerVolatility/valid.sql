-- catalog: builtin
create table users (id int, name text, created_at timestamptz);
create view user_names as select name from users;

-- expect_no_diagnostics

-- Declared STABLE or IMMUTABLE already.
create function user_name(user_id int) returns text stable language plpgsql as $$
begin
  return (select name from users where id = user_id);
end $$;

-- Volatile calls, writes, dynamic SQL, notices and procedure calls.
create function pick() returns float8 language plpgsql as $$
begin
  return random();
end $$;

create function touch(user_id int) returns int language plpgsql as $$
begin
  update users set created_at = now() where id = user_id;
  return user_id;
end $$;

create function count_of(t text) returns bigint language plpgsql as $$
declare
  n bigint;
begin
  execute format('select count(*) from %I', t) into n;
  return n;
end $$;

create function noisy_name(user_id int) returns text language plpgsql as $$
begin
  raise notice 'looking up %', user_id;
  return (select name from users where id = user_id);
end $$;

create function where_am_i() returns text language plpgsql as $$
declare
  stack text;
begin
  get diagnostics stack = pg_context;
  return stack;
end $$;

-- A view runs a query that isn't checked.
create function first_name() returns text language plpgsql as $$
begin
  return (select name from user_names limit 1);
end $$;

-- Nothing to return, triggers and procedures.
create function check_users() returns void language plpgsql as $$
begin
  perform 1 from users;
end $$;

create function users_trigger() returns trigger language plpgsql as $$
begin
  return new;
end $$;

create procedure read_users() language plpgsql as $$
begin
  perform 1 from users;
end $$;

do $$
begin
  perform 1 from users;
end $$;
