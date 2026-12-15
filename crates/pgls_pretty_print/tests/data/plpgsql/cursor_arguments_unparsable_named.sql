create function f(p1 int) returns int language plpgsql as $$
declare
  c cursor (p1 int, p2 int) for select p1, p2;
begin
  open c (p1 := p1, p2 := materialized p2);
  return 1;
end $$;
