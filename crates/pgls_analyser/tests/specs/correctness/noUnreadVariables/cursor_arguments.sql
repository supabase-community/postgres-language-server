-- expect_no_diagnostics
-- The arguments of OPEN and of a FOR loop over a cursor read their variables, by position or by
-- name.
create function f() returns void language plpgsql as $$
declare
  c cursor (a int, b int) for select a + b;
  opened int;
  named int;
  looped int;
begin
  opened := 1;
  named := 2;
  looped := 3;
  open c(opened, 0);
  close c;
  open c(b => 0, a := named);
  close c;
  for r in c(looped, 0) loop
    raise notice '%', r;
  end loop;
end
$$;
