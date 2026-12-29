create function f() returns void language plpgsql as $$
declare
  c cursor (name int, x int) for select name, x;
  d cursor (xs int[], y int) for select xs, y;
begin
  open c(x => 1, name => 2);
  close c;
  open c(x := 1 /* why */ + 1, name := 2);
  close c;
  open d(y => 1, xs => array[2, 3]);
  close d;
  open d(y := 1, xs := array[2 /* why */, 3]);
  close d;
  open d(array[2, 3], 1);
end $$;
