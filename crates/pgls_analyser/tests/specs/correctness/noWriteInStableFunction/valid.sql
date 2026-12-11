-- expect_no_diagnostics
create function f(a int) returns int stable language plpgsql as $$
declare
  x int;
  cur cursor for select id from t;
  -- Postgres only checks the query of a cursor when it opens it.
  unopened cursor for select id from t for update;
begin
  select id into x from t where id = a;
  open cur;
  perform set_config('app.user', 'x', true);
  -- FOR UPDATE skips the items of FROM that aren't tables, like functions and CTEs.
  perform 1 from generate_series(1, a) for update;
  with c as (select 1 as id) select id into x from c for update;
  execute 'select id from t' into x;
  -- Only constant dynamic SQL is checked.
  execute 'insert into t values (' || a || ')';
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
