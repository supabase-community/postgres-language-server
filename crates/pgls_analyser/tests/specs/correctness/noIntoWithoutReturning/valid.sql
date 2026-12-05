-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
declare
  x int;
begin
  insert into t values (a) returning id into x;
  update t set id = a returning id into x;
  delete from t where id = a returning id into x;
  select a into x;
  -- Dynamic SQL isn't checked.
  execute 'update t set id = 1' into x;
  return x;
end
$$;
