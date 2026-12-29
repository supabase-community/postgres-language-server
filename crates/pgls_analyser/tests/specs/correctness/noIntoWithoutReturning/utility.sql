-- Transaction commands and COPY where rows are needed: a cursor or RETURN QUERY.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create table items (id int);
create procedure p() language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  for r in execute 'commit' loop
    null;
  end loop;
  open c for execute 'copy items to stdout';
  open c for execute 'start transaction';
  open c for rollback;
end
$$;
create function f() returns setof int language plpgsql as $$
begin
  return query execute 'copy items from ''/tmp/items''';
end
$$;
