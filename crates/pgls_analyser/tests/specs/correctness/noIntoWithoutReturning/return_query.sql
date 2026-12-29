-- RETURN QUERY of a statement that returns no rows.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create table items (id int);
create function rttest() returns setof int language plpgsql as $$
begin
  return query select 10 into no_such_table;
  return query execute 'select 10 into no_such_table';
  return query insert into items values (1);
end;
$$;
