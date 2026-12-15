-- Reads no table and only calls IMMUTABLE functions and operators.
-- expect_lint/preferLowerVolatility
-- expect_lint/preferLowerVolatility
-- expect_lint/preferLowerVolatility
create function add_one(a int) returns int language plpgsql as $$
begin
  return a + 1;
end $$;

create function shout(t text) returns text stable language plpgsql as $$
declare
  u text := upper(t);
begin
  if length(u) > 3 then
    return u || '!';
  end if;
  return u || '1'::text;
end $$;

-- Reads a table: STABLE, not IMMUTABLE.
create table settings (name text, value text);
create function setting(n text) returns text language plpgsql as $$
begin
  return (select value from settings where name = n);
end $$;
