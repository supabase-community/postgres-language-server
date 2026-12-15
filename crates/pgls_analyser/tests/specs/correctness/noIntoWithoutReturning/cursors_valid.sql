-- expect_no_diagnostics
create table items (id int);
create function f(a int) returns void language plpgsql as $$
declare
  r record;
  c refcursor;
  d cursor for delete from items returning id;
  -- Postgres only runs the query of a cursor when it opens it.
  e cursor for update items set id = 1;
begin
  open c for insert into items values (1) returning id;
  for r in update items set id = 2 returning id loop
    null;
  end loop;
  open d;
  open c for execute 'select 1';
  for r in execute 'delete from items returning id' loop
    null;
  end loop;
  execute 'update items set id = 3 returning id' into r;
  -- Only constant dynamic SQL is checked.
  for r in execute 'delete from items where id = ' || a loop
    null;
  end loop;
  -- Without INTO, EXECUTE runs statements that return no rows.
  execute 'insert into items values (1)';
end
$$;
