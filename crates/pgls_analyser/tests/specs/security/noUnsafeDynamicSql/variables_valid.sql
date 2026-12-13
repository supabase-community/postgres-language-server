-- expect_no_diagnostics
create function app.purge(tab text, col text, keep boolean, n int) returns void language plpgsql as $$
declare
  sql text := 'delete from ' || quote_ident(tab);
  q text;
  m int := n;
  name text;
  label text;
begin
  -- Quoted values, constants and numbers.
  execute sql;
  q := format('select %I from t', col);
  execute q;
  execute 'delete from t where id = ' || m;
  q := 'select 1';
  execute q;
  -- The last assignment quotes the value.
  q := tab;
  q := quote_literal(q);
  execute 'select ' || q;
  tab := quote_ident(tab);
  execute 'truncate ' || tab;
  -- A query that selects quoted values.
  select string_agg(format('t.%I is null', t.name), ' and ') into q from t;
  execute 'delete from t where ' || q;
  select quote_ident(t.name), 1 into q, m from t;
  execute 'drop table ' || q;
  -- Not certain: one path assigns a quoted value, a call may assign it, a function of the
  -- schema, and the variable of a loop over an array.
  if keep then
    q := col;
  else
    q := quote_ident(col);
  end if;
  execute 'select ' || q;
  call app.lookup(name);
  execute 'select ' || name;
  label := app.sanitize(col);
  execute 'select ' || label;
  foreach name in array array['a', 'b'] loop
    execute 'select ' || name;
  end loop;
  -- A loop over integers may run its body zero times.
  q := 'select 1';
  for i in 1..n loop
    q := q || ', ' || col;
  end loop;
  execute q;
  -- A value assigned after the statement, outside of a loop.
  q := quote_ident(col);
  execute 'select ' || q;
  q := col;
end
$$;
