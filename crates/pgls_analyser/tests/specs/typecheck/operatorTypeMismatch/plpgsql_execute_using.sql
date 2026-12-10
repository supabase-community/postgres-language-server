-- The $n of constant dynamic SQL have the types of the values of USING.
create function f(n int4, d date) returns void language plpgsql as $$
declare
  x bool;
  r record;
begin
  -- expect_lint/operatorTypeMismatch
  execute 'select $1 = $2' using n, d into x;
  -- An unknown literal is text.
  -- expect_lint/operatorTypeMismatch
  execute 'select $1 = 1' using 'a' into x;
  -- expect_lint/operatorTypeMismatch
  for r in execute 'select $1 = 1' using d + 1 loop
    null;
  end loop;
  execute 'select $1 = $2' using n, 1::int8 into x;
  execute 'select $1 || $2' using 'a', n into x;
  -- A value whose type isn't known leaves $n unknown.
  select 1 as id into r;
  execute 'select $1 = $2' using r.id, d into x;
  -- So does a $n without a value.
  execute 'select $1 = $2' using d into x;
end $$;
