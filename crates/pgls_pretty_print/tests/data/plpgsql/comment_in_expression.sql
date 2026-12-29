create function f(a int) returns int language plpgsql as $$
begin
  return a /* doubled */ * 2;
end $$;
