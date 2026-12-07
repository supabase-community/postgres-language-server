-- expect_no_diagnostics
create function f(a int, t text) returns setof int language plpgsql as $$
declare
  r record;
begin
  execute 'select $1, $2' using a, t;
  for r in execute 'select $1' using a loop
    null;
  end loop;
  -- `$1` in a string of the SQL is no parameter.
  execute 'select ''$1''';
  -- The `$n` of a prepared statement and of a function body are their own.
  execute 'prepare p as select $1';
  execute 'create function h(int) returns int return $1';
  -- SQL built at run time isn't checked.
  execute 'select ' || '$1';
  execute format('select $1');
  execute t;
  -- SQL that doesn't parse is left to the syntax check.
  execute 'select $1 from';
  -- Static SQL reads the function's parameters.
  return query select $1;
end
$$;
