-- Queries, several columns or variables, records, and assignments.
-- expect_no_diagnostics
create table t (a int, b int);

create function f(a int) returns int language plpgsql as $$
declare
  x int;
  y int;
  r record;
begin
  select a into x from t;
  select 1, 2 into x, y;
  select 1 into x where a > 0;
  select 1 as a, 2 as b into r;
  select * into r from t;
  x := a * 2;
  perform 1;
  return x;
end
$$;
