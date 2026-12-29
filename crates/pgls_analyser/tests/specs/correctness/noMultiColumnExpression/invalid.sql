-- Expressions with several columns: in a default, an assignment, a condition, a RETURN, a
-- query, a nested block, an exception handler, a DO block and a quoted body.
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
-- expect_lint/noMultiColumnExpression
create table t (a int, b int);

create function f() returns int language plpgsql as $$
declare
  x int := 1, 2;
  y int;
begin
  x := 1, 2;
  if x > 0, y > 0 then
    return x, y;
  end if;
  begin
    x := a, b from t;
  exception when others then
    x := 1, 2, 3;
  end;
  return x;
end
$$;

do $$ declare x int; begin x := 1, 2; end $$;

create function g() returns text language plpgsql as 'begin return ''a'', ''b''; end';
