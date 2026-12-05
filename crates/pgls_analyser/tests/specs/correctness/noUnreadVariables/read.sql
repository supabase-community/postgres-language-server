-- expect_no_diagnostics
-- The target of an assignment is read where its value or subscripts name it.
create function f() returns int[] language plpgsql as $$
declare
  counter int := 0;
  i int := 1;
  arr int[] := '{}';
  total int;
begin
  counter := counter + 1;
  arr[i] := counter;
  -- Read by RETURN of an expression and in a query.
  select sum(x) into total from unnest(arr) x;
  if total > 0 then
    return arr;
  end if;
  return null;
end
$$;

-- Never assigned: noUnusedVariables reports it.
create function g() returns void language plpgsql as $$
declare
  x int;
begin
end
$$;

-- A record read through its fields, a variable read by RETURN without an expression.
create function h() returns int language plpgsql as $$
declare
  r record;
  n int;
begin
  select 1 as a into r;
  n := r.a;
  return n;
end
$$;
