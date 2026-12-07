-- expect_no_diagnostics
create function f(a int) returns int stable language plpgsql as $$
declare
  x int;
begin
  select id into x from t where id = a;
  perform set_config('app.user', 'x', true);
  -- FOR UPDATE skips the items of FROM that aren't tables, like functions and CTEs.
  perform 1 from generate_series(1, a) for update;
  with c as (select 1 as id) select id into x from c for update;
  -- Dynamic SQL isn't checked.
  execute 'insert into t values (1)';
  return x;
end
$$;

-- Volatile functions, procedures and DO blocks may write.
create function g(a int) returns void language plpgsql as $$
begin
  insert into t values (a);
end
$$;

create function h(a int) returns void volatile language plpgsql as $$
begin
  insert into t values (a);
end
$$;

do $$
begin
  insert into t values (1);
end
$$;
