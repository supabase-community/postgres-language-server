-- expect_no_diagnostics
create function f(a int, t text) returns setof int language plpgsql as $$
begin
  delete from queue where done;
  execute 'delete from queue where id = $1' using a;
  execute 'select ' || t;
  execute format('select * from %I', t);
  execute t;
  -- SQL that doesn't parse is left to the syntax check.
  execute 'select from from';
  return query execute 'select $1' using a;
  -- A plain SELECT INTO stores in variables.
  execute 'select 1 as id into items';
end
$$;
