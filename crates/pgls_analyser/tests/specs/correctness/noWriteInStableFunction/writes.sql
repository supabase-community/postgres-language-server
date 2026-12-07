-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
-- expect_lint/noWriteInStableFunction
create function f(a int) returns setof int stable language plpgsql as $$
declare
  r record;
begin
  insert into t values (a);
  for r in update t set id = a returning id loop
    null;
  end loop;
  return query delete from t where id = a returning id;
  with d as (delete from t returning id) select count(*) into r from d;
  perform 1 from t where id = a for update;
  create temp table tmp (a int);
exception when others then
  call p(a);
end
$$;

create function g(a int) returns int language plpgsql immutable as 'begin set search_path = public; return a; end';
