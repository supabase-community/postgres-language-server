create function f(lo int) returns int language plpgsql as $$
declare
  c cursor (a int, b int) for select a, b;
begin
  open c (lo from generate_series(1, 2) as lo, 2);
  return 1;
end $$;
