-- expect_no_diagnostics
create function f(a int, t text) returns setof int language plpgsql as $$
declare
  r record;
begin
  execute 'select $1, $2' using a, t;
  execute 'select $2, $1' using a, t;
  for r in execute 'select $1, $1' using a loop
    null;
  end loop;
  execute 'select 1';
  -- The `$n` of a prepared statement are its own, which isn't certain.
  execute 'prepare p as select $1' using a;
  -- SQL built at run time isn't checked.
  execute 'select ' || '1' using a;
  execute format('select %s', 1) using a;
  execute t using a;
  -- SQL that doesn't parse is left to the syntax check.
  execute 'select from from' using a;
  return query execute 'select $1' using a;
end
$$;
