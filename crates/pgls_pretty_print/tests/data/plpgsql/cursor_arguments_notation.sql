create function f(lo int) returns setof record language plpgsql as $$
declare
  c cursor (a int, "B" int) for select x from generate_series(a, "B") as x;
  r record;
begin
  open c (a := 1 from t, "B" := 2);
  close c;
  open c (a => lo+1, "B" => 2);
  close c;
  open c ("B" := 3, a => lo);
  close c;
  for r in c (lo, "B" => lo*2) loop return next r; end loop;
end $$;
