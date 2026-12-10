-- expect_no_diagnostics
create table settings (name text, value text);

-- Reads a table.
create function setting(n text) returns text stable language plpgsql as $$
begin
  return (select value from settings where name = n);
end $$;

-- `date` converts to `timestamptz` with the time zone.
create function next_day(d date) returns date stable language plpgsql as $$
begin
  return d + 1;
end $$;

-- A cast that isn't of a literal.
create function as_text(n int) returns text stable language plpgsql as $$
begin
  return n::text;
end $$;

-- Calls a STABLE function.
create function today_text() returns text stable language plpgsql as $$
begin
  return now()::text;
end $$;

-- Already IMMUTABLE.
create function add_two(a int) returns int immutable language plpgsql as $$
begin
  return a + 2;
end $$;
