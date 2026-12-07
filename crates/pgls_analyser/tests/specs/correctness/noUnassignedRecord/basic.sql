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
