-- INTO takes the rows of the last statement of constant dynamic SQL.
create table items (id int, total int, extra int);
create function typecheck_into_execute_several(out lo int, out hi int) language plpgsql as $$
begin
  -- expect_lint/intoTargetMismatch
  execute 'select 1, 2; select 1' into lo, hi;
  execute 'select 1; select 1, 2' into lo, hi;
  -- Postgres parses each statement after the ones before it ran, so the statement after one
  -- that may change the catalog isn't checked.
  execute 'alter table items drop column extra; select * from items' into lo, hi;
end
$$;
