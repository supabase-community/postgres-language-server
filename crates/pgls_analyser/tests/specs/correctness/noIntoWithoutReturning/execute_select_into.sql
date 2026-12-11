-- EXECUTE of a SELECT INTO, which Postgres doesn't implement.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create function f() returns void language plpgsql as $$
declare
  r record;
begin
  execute 'select 1 as id into items';
  execute 'select 1 as id into items' into r;
  -- Postgres reads the result of the last statement.
  execute 'select 1; select 1 as id into items';
end
$$;
