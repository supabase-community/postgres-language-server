-- expect_no_diagnostics
-- Reading the loop variable, assigning a variable of the same name outside the loop, and a
-- loop over a query, whose variable is the function's.
create function f() returns int language plpgsql as $$
declare
  i int := 0;
  r record;
  total int := 0;
begin
  for i in 1..3 loop
    total := total + i;
  end loop;
  i := 10;
  for r in select 1 as a loop
    r := null;
  end loop;
  if not found then
    return i;
  end if;
  return total;
end
$$;
