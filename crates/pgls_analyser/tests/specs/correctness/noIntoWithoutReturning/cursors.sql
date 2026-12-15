-- OPEN, FOR loops and EXECUTE ... INTO over a statement that returns no rows.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create table items (id int);
create function f() returns void language plpgsql as $$
declare
  r record;
  c refcursor;
  d cursor for delete from items;
  e cursor (n int) for update items set id = n;
begin
  open c for insert into items values (1);
  for r in update items set id = 2 loop
    null;
  end loop;
  open d;
  for r in e(1) loop
    null;
  end loop;
  open c for execute 'insert into items values (1)';
  for r in execute 'delete from items' loop
    null;
  end loop;
  execute 'update items set id = 3' into r;
end
$$;
