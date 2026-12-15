-- A value passed through a string function, COALESCE, GREATEST, LEAST, CASE, NULLIF, a cast
-- to a string type or COLLATE stays unsafe.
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
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
create function app.purge(tab text, keep boolean) returns void language plpgsql as $$
declare
  q text;
begin
  execute 'delete from ' || upper(tab);
  execute 'delete from ' || pg_catalog.lower(tab);
  execute concat('delete from ', tab);
  execute concat_ws(' ', 'delete from', tab);
  execute 'delete from ' || coalesce(tab, 't');
  execute 'delete from ' || greatest(tab, 'a');
  execute 'delete from ' || least('z', tab);
  execute 'delete from ' || case when keep then 't' else tab end;
  execute 'delete from ' || nullif(tab, '');
  execute 'delete from ' || tab::varchar;
  execute 'delete from ' || cast(tab as name);
  execute 'delete from ' || (tab collate "C");
  q := upper(coalesce(tab, 't'));
  execute 'delete from ' || q;
end
$$;
