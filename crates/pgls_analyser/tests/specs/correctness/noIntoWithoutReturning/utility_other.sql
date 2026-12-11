-- Other utility statements return no rows either, so a cursor and RETURN QUERY can't run them.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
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
  open c for execute 'create table other (id int)';
  for r in execute 'vacuum items' loop
    null;
  end loop;
  open c for execute 'move next from d';
  open c for truncate items;
  return query execute 'analyze items';
  -- Each statement must return rows.
  return query execute 'select 1; alter table items add column total int';
  return query execute 'alter materialized view totals rename to sums';
  return query execute 'create table copied as select * from items';
  return query reset all;
end
$$;
