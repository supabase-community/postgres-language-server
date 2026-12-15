-- FOREACH over values that aren't arrays, and loop variables that don't match the SLICE.
create function typecheck_foreach(items text, numbers int[], grid int[]) returns int language plpgsql as $$
declare
  total int := 0;
  item int;
  part int[];
  r record;
begin
  -- expect_lint/plpgsqlTypeMismatch
  foreach item in array items loop
    total := total + item;
  end loop;
  begin
    -- expect_lint/plpgsqlTypeMismatch
    foreach part in array numbers loop
      null;
    end loop;
  exception when others then
    -- expect_lint/plpgsqlTypeMismatch
    foreach item slice 1 in array grid loop
      null;
    end loop;
  end;
  -- expect_lint/plpgsqlTypeMismatch
  foreach r slice 1 in array grid loop
    null;
  end loop;
  -- expect_lint/plpgsqlTypeMismatch
  foreach item in array row(1, 2) loop
    null;
  end loop;
  return total;
end
$$;

-- expect_lint/plpgsqlTypeMismatch
create function typecheck_foreach_quoted(n int) returns void language plpgsql as '
declare
  i int;
begin
  foreach i in array n loop
    null;
  end loop;
end';

do $$
declare
  i int;
begin
  -- expect_lint/plpgsqlTypeMismatch
  foreach i in array now() loop
    null;
  end loop;
end
$$;
