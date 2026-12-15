-- Fields used in a loop before a later statement of the loop assigns the record: the first run
-- that gets there fails.
create function first_run_loop() returns int language plpgsql as $$
declare
  r record;
  total int := 0;
begin
  loop
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
    select total + 1 as id into r;
    exit when r.id > 3;
  end loop;
  return total;
end
$$;

create function first_run_while(n int) returns int language plpgsql as $$
declare
  r record;
  total int := 0;
begin
  while total < n loop
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
    select total + 1 as id into r;
  end loop;
  return total;
end
$$;

create function first_run_for_query(n int) returns int language plpgsql as $$
declare
  r record;
  x record;
  total int := 0;
begin
  for x in select g as id from generate_series(1, n) as g loop
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
    select x.id as id into r;
  end loop;
  return total;
end
$$;

create function first_run_foreach(ids int[]) returns int language plpgsql as $$
declare
  r record;
  i int;
  total int := 0;
begin
  foreach i in array ids loop
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
    select i as id into r;
  end loop;
  return total;
end
$$;

-- A `CONTINUE` or an `EXIT` before the read leaves the run before the assignment too, and an
-- assignment after the read in the same run only comes after it, also in an `IF`.
create function first_run_after_continue(n int) returns int language plpgsql as $$
declare
  r record;
  total int := 0;
begin
  loop
    exit when n <= 0;
    n := n - 1;
    continue when n % 2 = 0;
    -- expect_lint/noUnassignedRecord
    total := total + r.id;
    if n > 2 then
      select n as id into r;
    end if;
  end loop;
  return total;
end
$$;

-- Nested loops: the first run of the inner loop in the first run of the outer one, also when
-- a `CONTINUE` starts the outer loop over before the read.
create function first_run_nested(n int) returns int language plpgsql as $$
declare
  r record;
  s record;
  total int := 0;
begin
  for i in 1..n loop
    for j in 1..n loop
      -- expect_lint/noUnassignedRecord
      total := total + r.id;
      select i + j as id into r;
    end loop;
  end loop;
  <<outer>>
  loop
    loop
      continue outer when total % 2 = 0;
      -- expect_lint/noUnassignedRecord
      total := total + s.id;
      select total as id into s;
      exit outer;
    end loop;
  end loop;
  return total;
end
$$;

-- `RETURN NEXT` and a default of a block in a loop, before a later statement of the loop
-- assigns the record.
create function first_run_return_next(n int) returns setof record language plpgsql as $$
declare
  r record;
begin
  for i in 1..n loop
    -- expect_lint/noUnassignedRecord
    return next r;
    select i as id into r;
  end loop;
end
$$;

create function first_run_default(n int) returns int language plpgsql as $$
declare
  r record;
  total int := 0;
begin
  for i in 1..n loop
    declare
      -- expect_lint/noUnassignedRecord
      x int := r.id;
    begin
      total := total + x;
    end;
    select i as id into r;
  end loop;
  return total;
end
$$;
