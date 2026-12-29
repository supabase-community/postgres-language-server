-- FETCH of a bound cursor into variables that can't hold the columns of the cursor's query.
create function typecheck_fetch_types(k int) returns int language plpgsql as $$
declare
  m int;
  ids int[];
  c cursor for select true;
  d cursor (n int) for select n, n;
begin
  open c;
  -- expect_lint/assignmentTypeMismatch
  fetch c into m;
  open d(k);
  -- expect_lint/assignmentTypeMismatch
  fetch d into m, ids;
  return m;
end
$$;
