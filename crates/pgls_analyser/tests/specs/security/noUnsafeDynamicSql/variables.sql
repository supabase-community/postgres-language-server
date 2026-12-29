-- A variable or parameter whose value at the statement is certainly unsafe: the last value
-- assigned to it on every path, or else every value assigned to it.
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
create function app.purge(tab text, col text, keep boolean) returns void language plpgsql as $$
declare
  sql text := 'delete from ' || tab;
  q text;
  name text;
  msg text;
  c cursor for select t.name from t;
begin
  -- The default of a variable.
  execute sql;
  -- The last assignment, also through another variable, and in a nested block.
  q := 'select ' || col;
  execute q || ' from t';
  declare inner_q text := q;
  begin
    execute inner_q;
  end;
  -- A parameter that the function assigns an unquoted value.
  col := lower(col);
  execute 'select ' || col;
  -- The targets of INTO, FETCH and GET DIAGNOSTICS, and the variable of a loop over a query.
  select t.name into name from t limit 1;
  execute 'drop table ' || name;
  select 1, upper(t.name) into msg, name from t;
  execute 'drop table ' || name;
  select col into name;
  execute 'select ' || name;
  open c;
  fetch c into name;
  execute 'drop table ' || name;
  get diagnostics msg = pg_context;
  execute 'select ' || msg;
  for name in select t.name from t loop
    execute 'drop table ' || name;
  end loop;
  -- Every assignment is unsafe, on each path.
  if keep then
    q := 'select ' || tab;
  else
    q := tab;
  end if;
  execute q;
end
$$;
