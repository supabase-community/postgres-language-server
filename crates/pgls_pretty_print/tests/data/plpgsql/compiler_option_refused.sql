create function f(a int) returns int language plpgsql as $$
#variable_conflict use_column
begin
  return a;
end $$;
