-- Constant dynamic SQL with several statements where Postgres needs one, or rows from each.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create table items (id int);
create function f() returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  open c for execute 'select 1; select 2';
  for r in execute 'select 1; select 2' loop
    null;
  end loop;
  -- INTO takes the rows of the last statement.
  execute 'select 1; insert into items values (1)' into r;
  -- Each statement must return rows.
  return query execute 'select 1; insert into items values (1)';
end
$$;
