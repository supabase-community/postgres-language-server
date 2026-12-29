-- FETCH of a bound cursor into more or fewer variables than the cursor's query returns.
create table typecheck_fetch (id int, name text);

create function typecheck_fetch_counts(k int) returns int language plpgsql as $$
declare
  a int;
  b int;
  c cursor for select id from typecheck_fetch;
  d cursor (n int) for select n, n + 1, n + 2;
begin
  open c;
  -- expect_lint/intoTargetMismatch
  fetch c into a, b;
  open d(k);
  -- expect_lint/intoTargetMismatch
  fetch next from d into a, b;
  move d;
  return a;
end
$$;
