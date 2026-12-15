-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
declare
  x int;
  r record;
begin
  select a + 1 into x;
  select * into strict r from t where id = a;
  perform pg_sleep(0);
  insert into t values (a);
  insert into t values (a) returning id into x;
  update t set id = a where false;
  for r in select * from t loop
    null;
  end loop;
  -- Dynamic SQL discards the rows.
  execute 'select 1';
  return x;
end
$$;

do $$
declare
  n int;
begin
  select count(*) into n from t;
end
$$;
