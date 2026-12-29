-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
create function app.purge(tab text, col varchar, val character(3), schema_name name)
returns setof bigint language plpgsql security definer as $$
declare
  n bigint;
  r record;
  c refcursor;
begin
  -- Each statement that runs dynamic SQL.
  execute 'delete from ' || tab;
  for r in execute 'select ' || col || ' from t' loop
    null;
  end loop;
  open c for execute 'select * from ' || schema_name || '.t';
  return query execute 'select count(*) from t where c = ''' || val || '''';
  -- In nested blocks and exception handlers.
  begin
    begin
      execute 'truncate ' || (tab || '_log');
    end;
  exception when others then
    execute 'drop table ' || tab;
  end;
  -- The whole query, by number, and with OPERATOR(pg_catalog.||).
  execute tab;
  execute 'select ' || $2;
  execute 'select ' operator(pg_catalog.||) col;
end
$$;
