-- The value of an argument of a cursor with a FROM, also in an argument named out of the order of
-- the parameters.
-- expect_lint/noQueryInExpression
-- expect_lint/noQueryInExpression
create table t (a int);

create function f() returns void language plpgsql as $$
declare
  c cursor (k int, m int) for select k + m;
begin
  open c(a from t, 2);
  close c;
  open c(m := max(a) from t, k := 1);
end
$$;
