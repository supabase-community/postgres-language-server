-- A parameter of a cursor that the cursor's query doesn't read. OPEN and a FOR loop over the
-- cursor assign it, which isn't a use. One that the query reads, also qualified by the name of
-- the cursor, is used.
-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
create function f() returns int language plpgsql as $$
declare
  c cursor (k int, unused int) for select k;
  d cursor (never int) for select 1;
  e cursor (q int) for select e.q;
  r record;
  v int;
begin
  open c(1, 2);
  close c;
  open d(4);
  close d;
  for r in e(3) loop v := r.q; end loop;
  return v;
end
$$;
