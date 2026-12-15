-- Lists that aren't the value of one expression: the arguments of a cursor, the parameters of
-- RAISE and USING, the values of a simple CASE, row constructors, a `*` and INTO lists.
-- expect_no_diagnostics
create function f(x int, y int) returns record language plpgsql as $$
declare
  r record;
  c cursor (k int, l int) for select k, l;
begin
  open c(1, 2);
  close c;
  for r in c(3, 4) loop
    raise notice '% %', r.k, r.l;
  end loop;
  execute 'select $1, $2' into x, y using x, y;
  case x when 1, 2 then null; else null; end case;
  r := (x, y);
  r := r.*;
  select 1, 2 into x, y;
  return (x, y);
end
$$;
