-- A cursor over a variable whose value is certainly a statement that returns no rows.
create table items (id int);
create function f() returns void language plpgsql as $$
declare
  c refcursor;
  sql text;
  nothing text := ';';
begin
  -- expect_lint/noIntoWithoutReturning
  sql := 'insert into items values (1)';
  open c for execute sql;
  -- expect_lint/noIntoWithoutReturning
  open c for execute nothing;
end
$$;
