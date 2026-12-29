-- expect_lint/noUnsafeDynamicSql
create function app.purge(tab text) returns void language plpgsql as '
begin
  execute ''delete from '' || tab;
end';
