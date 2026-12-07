-- A word after an expression is a label: in an assignment, a condition, a RAISE parameter, a
-- default, a nested block, an exception handler, a DO block and a quoted body.
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
create function f() returns void language plpgsql as $$
declare
  v int := 1 one;
begin
  v := 10 x;
  if v = 10 and then
    raise notice '%', v xx;
  end if;
  begin
    v := v + 1 as next;
  exception when others then
    v := 0 zero;
  end;
end
$$;

do $$ declare v int; begin v := 1 y; end $$;

create function g() returns text language plpgsql as 'begin return ''a'' || ''b'' c; end';
