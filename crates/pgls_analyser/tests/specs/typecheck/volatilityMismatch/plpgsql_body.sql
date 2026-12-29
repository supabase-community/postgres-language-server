create table settings (name text, value text);

create function setting(setting_name text) returns text immutable language plpgsql as $$
declare
  -- expect_lint/volatilityMismatch
  started timestamptz := clock_timestamp();
  result text;
begin
  -- expect_lint/volatilityMismatch
  select value into result from settings where name = setting_name;
  begin
    if result is null then
      -- expect_lint/volatilityMismatch
      result := now()::text;
    end if;
  exception when others then
    -- expect_lint/volatilityMismatch
    result := random()::text;
  end;
  return result;
end $$;

-- A body in quotes.
-- expect_lint/volatilityMismatch
create function lucky() returns float8 stable language plpgsql as 'begin return random(); end';

-- Allowed: no volatility to break.
create procedure log_now() language plpgsql as $$
begin
  perform random();
end $$;

do $$
begin
  perform random();
end $$;

create function stable_setting(setting_name text) returns text stable language plpgsql as $$
begin
  return (select value from settings where name = setting_name) || now()::text;
end $$;
