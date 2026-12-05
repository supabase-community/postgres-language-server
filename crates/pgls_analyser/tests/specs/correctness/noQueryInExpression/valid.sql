-- Subqueries and SQL statements, which are queries of their own.
-- expect_no_diagnostics
create table t (a int);

create function f() returns setof int language plpgsql as $$
declare
  n bigint := (select count(*) from t);
  r record;
begin
  select count(*) into n from t;
  perform a from t;
  for r in select a from t loop
    return next r.a;
  end loop;
  return query select a from t where a > 0;
  execute 'select a from t' into n;
  if exists (select from t) then
    n := n + 1;
  end if;
end
$$;
