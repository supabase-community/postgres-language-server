create function f(int) returns int language plpgsql as $$
declare
  a alias for $1;
begin
  return a;
end $$;
