-- The volatility that the file leaves the function with.
-- expect_lint/preferLowerVolatility
-- expect_lint/preferLowerVolatility
create table users (id int, name text);

-- Made STABLE or IMMUTABLE by a later ALTER FUNCTION.
create function a() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
alter function a() stable;

create function b(x int) returns int stable language plpgsql as $$
begin
  return x + 1;
end $$;
alter function b(integer) immutable;

-- Made VOLATILE by a later ALTER FUNCTION: it could be STABLE.
create function c() returns text stable language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
alter function c() volatile;

-- Renamed, then made STABLE under the new name.
create function d() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
alter function d() rename to d2;
alter function d2() stable;

-- Replaced: only the replacing function is checked.
create function e() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
create or replace function e() returns text stable language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;

-- Dropped, then created again: both are checked.
create function f() returns text language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
drop function f();
create function f() returns text stable language plpgsql as $$
begin
  return (select name from users order by id limit 1);
end $$;
