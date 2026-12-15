-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
declare
  x int;
begin
  insert into t values (a) returning id into x;
  update t set id = a returning id into x;
  delete from t where id = a returning id into x;
  select a into x;
  execute 'update t set id = 1 returning id' into x;
  -- Only constant dynamic SQL is checked.
  execute 'update t set id = ' || a into x;
  return x;
end
$$;
