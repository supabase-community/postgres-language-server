create table settings (name text, value text);

-- expect_lint/volatilityMismatch
create function setting(setting_name text) returns text immutable language sql
  as $$ select value from settings where name = setting_name $$;

-- expect_lint/volatilityMismatch
create function today_utc() returns timestamptz immutable language sql
  as $$ select now() $$;

-- An operator of the function: `timestamptz + interval` depends on the time zone.
-- expect_lint/volatilityMismatch
create function next_day(t timestamptz) returns timestamptz immutable language sql
  as $$ select t + interval '1 day' $$;

-- expect_lint/volatilityMismatch
create function pick() returns float8 stable language sql
  return random();

-- One finding per statement, at the most volatile call.
-- expect_lint/volatilityMismatch
create function noisy() returns float8 immutable begin atomic
  select random() + extract(epoch from now()) from settings;
end;

-- Allowed: a STABLE function may read tables and call STABLE functions.
create function setting_now(setting_name text) returns text stable language sql
  as $$ select value || now()::text from settings where name = setting_name $$;

create function add_one(n int) returns int immutable language sql
  as $$ select n + 1 $$;

create function anything() returns float8 language sql
  as $$ select random() $$;

-- A statement that writes isn't reported here.
create function bump() returns void stable language sql
  as $$ insert into settings values ('a', random()::text) $$;
