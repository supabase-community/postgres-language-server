create function f(lo int) returns setof record language plpgsql as $$
declare
  c scroll cursor (a int, b int) for select x from generate_series(a, b) as x;
  u refcursor;
  r record;
begin
  for r in c(lo, lo + 10) loop return next r; end loop;
  for r in c(b := 5, a := lo) loop return next r; end loop;
  open c(1, 2);
  fetch next from c into r;
  fetch prior from c into r;
  fetch first from c into r;
  move forward 2 from c;
  fetch relative 2 from c into r;
  fetch absolute 3 from c into r;
  move forward all from c;
  close c;
  open u no scroll for select 1;
  move u;
  close u;
end $$;
