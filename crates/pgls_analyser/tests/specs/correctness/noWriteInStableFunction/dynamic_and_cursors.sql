-- Constant dynamic SQL and the queries of bound cursors that write.
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
create function f(a int) returns setof int stable language plpgsql as $$
declare
  r record;
  c refcursor;
  locked cursor for select id from t for update;
  shared cursor (n int) for select id from t where id = n for share;
begin
  execute 'insert into t values (1)';
  return query execute 'delete from t returning id';
  open locked;
  for r in shared(a) loop
    null;
  end loop;
end
$$;
