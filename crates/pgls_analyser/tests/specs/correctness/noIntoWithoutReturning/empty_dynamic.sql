-- A string without a statement returns no rows, so RETURN QUERY EXECUTE and a cursor can't run it.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create function f() returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  return query execute '';
  return query execute '  -- nothing to run
  ';
  return query execute ';';
  open c for execute '/* nothing */';
  for r in execute ' ' loop
    null;
  end loop;
end
$$;
