-- Expressions with a FROM, DISTINCT, GROUP BY or HAVING: in an assignment, a condition, a default, after a
-- missing semicolon, in a nested block, an exception handler, a DO block and a quoted body.
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
create table t (a int);

create function f() returns bigint language plpgsql as $$
declare
  n bigint := count(*) from t;
  v int;
begin
  n := max(a) from t where a > 0;
  if a > 0 from t then
    v := 1
    delete from t where a = 10;
  end if;
  begin
    v := 1 group by 1;
  exception when others then
    v := distinct 1;
  end;
  return n;
end
$$;

do $$ declare v int; begin v := a from t limit 1; end $$;

create function g() returns text language plpgsql as 'begin return relname from pg_class where relname = ''t''; end';
