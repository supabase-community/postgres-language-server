-- expect_no_diagnostics
create table items (id int);
create function f() returns setof int language plpgsql as $$
declare
  r record;
begin
  -- INTO takes the rows of the last statement.
  execute 'insert into items values (1); select 1' into r;
  return query execute 'select 1; select 2';
  -- Without INTO, EXECUTE runs any statements.
  execute 'insert into items values (1); select 1 into new_items; delete from items';
end
$$;
