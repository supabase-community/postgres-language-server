-- `%s` inserts the argument as it is, also inside a concatenation, and with a position.
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
create function app.explain(query text, opts text, tab text) returns setof text language plpgsql as $$
declare
  ln text;
begin
  for ln in execute format('explain (%2$s) %1$s', query, opts) loop
    return next ln;
  end loop;
  execute 'select 1; ' || format('delete from %I where %s', tab, tab);
end
$$;
