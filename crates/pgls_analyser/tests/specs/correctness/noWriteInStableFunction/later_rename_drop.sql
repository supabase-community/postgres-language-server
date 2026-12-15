-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
create table counters (name text, value int);

-- Renamed or moved, then made volatile under the new name.
create function a() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function a() rename to a2;
alter function a2() volatile;

create schema moved;
create function b() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function b() set schema moved;
alter function moved.b() volatile;

-- Dropped: later statements are of a new function.
create function c() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
drop function c();
create function c() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
alter function c() volatile;

create function d() returns void stable language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
drop function d();
create or replace function d() returns void language plpgsql as $$
begin
  update counters set value = value + 1;
end
$$;
