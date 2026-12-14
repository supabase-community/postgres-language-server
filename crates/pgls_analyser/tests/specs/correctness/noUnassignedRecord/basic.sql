-- Records whose fields are used, but that nothing assigns.
create function unassigned_read() returns text language plpgsql as $$
declare
  -- expect_lint/noUnassignedRecord
  r record;
begin
  return r.name;
end
$$;

create function unassigned_nested(n int) returns int language plpgsql as $$
begin
  declare
    -- expect_lint/noUnassignedRecord
    acc record;
  begin
    acc.total := n;
  exception when others then
    return acc.total;
  end;
  return 0;
end
$$;

-- expect_lint/noUnassignedRecord
create function unassigned_quoted() returns text language plpgsql as '
declare
  r record;
begin
  return r.name;
end';

do $$
declare
  -- expect_lint/noUnassignedRecord
  r record;
begin
  raise notice '%', r.id;
end
$$;

-- Fields used before the record is assigned on any path, while a statement after assigns it.
create function read_before_assignment() returns text language plpgsql as $$
declare
  r record;
begin
  -- expect_lint/noUnassignedRecord
  raise notice '%', r.name;
  select 'x' as name into r;
  return r.name;
end
$$;

create function field_assigned_before_assignment() returns int language plpgsql as $$
declare
  r record;
begin
  -- expect_lint/noUnassignedRecord
  r.id := 1;
  select 2 as id into r;
  return r.id;
end
$$;

create function read_in_condition(n int) returns int language plpgsql as $$
declare
  r record;
begin
  -- expect_lint/noUnassignedRecord
  if r.id is null then
    select n as id into r;
  end if;
  return r.id;
end
$$;

create function read_in_loop_condition(n int) returns int language plpgsql as $$
declare
  r record;
begin
  -- expect_lint/noUnassignedRecord
  while r.id < n loop
    -- The body too, although the condition fails before control gets there.
    -- expect_lint/noUnassignedRecord
    select r.id + 1 as id into r;
  end loop;
  return r.id;
end
$$;

create function read_in_loop(n int) returns int language plpgsql as $$
declare
  r record;
  total int := 0;
begin
  for i in 1..n loop
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
  end loop;
  select total as id into r;
  return r.id;
end
$$;

create function read_in_reentered_block() returns int language plpgsql as $$
begin
  for i in 1..3 loop
    declare
      r record;
    begin
      if i > 1 then
        -- expect_lint/noUnassignedRecord
        raise notice '%', r.id;
      end if;
      select i as id into r;
    end;
  end loop;
  return 0;
end
$$;
