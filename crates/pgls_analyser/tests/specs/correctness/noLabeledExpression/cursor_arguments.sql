-- A word after the value of an argument of a cursor is a label, also in an argument named out of
-- the order of the parameters. The names of named arguments, which PL/pgSQL writes as labels of
-- the query that it builds of them, aren't.
-- expect_lint/noLabeledExpression
-- expect_lint/noLabeledExpression
create function f(x int) returns void language plpgsql as $$
declare
  c cursor (k int, m int) for select k + m;
  r record;
begin
  open c(x y, 2);
  close c;
  for r in c(m := 1, k := x z) loop end loop;
  open c(m := 1, k := x);
end
$$;
