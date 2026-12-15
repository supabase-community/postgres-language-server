-- SELECT of an expression into a variable: also STRICT, in a nested block, an exception
-- handler, a DO block and a quoted body.
-- expect_lint/preferAssignment
-- expect_lint/preferAssignment
-- expect_lint/preferAssignment
-- expect_lint/preferAssignment
-- expect_lint/preferAssignment
-- expect_lint/preferAssignment
create function f(a int) returns int language plpgsql as $$
declare x int;
begin
  select a * 2 into x;
  select x + 1 into strict x;
  begin
    select 0 into x;
  exception when others then
    select -1 into x;
  end;
  return x;
end
$$;

do $$ declare x int; begin select 1 into x; end $$;

create function g() returns text language plpgsql as 'declare x text; begin select ''a'' into x; return x; end';
