-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
create table counters (name text, value int);

-- Made volatile by a later ALTER FUNCTION.
create function a() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function a() volatile;

-- Another overload.
create function b(x int) returns void stable language plpgsql as $$
begin
  update counters set value = value + x;
end
$$;
alter function b(text) volatile;

-- Made stable by a later ALTER FUNCTION.
create function c() returns void language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function c() stable;

-- Replaced: the replacing function has the volatility of its own CREATE.
create function d() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function d() volatile;
create or replace function d() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;

create function e() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
create or replace function e() returns void language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
