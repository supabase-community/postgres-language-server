-- A parameter or variable of a domain over a string type is a string too.
-- expect_lint/noUnsafeDynamicSql
-- expect_lint/noUnsafeDynamicSql
create domain app.label as text;
create domain app.short_label as app.label check (length(value) < 10);
create function app.purge(tab app.label, col app.short_label) returns void language plpgsql as $$
declare
  q app.label := 'select ' || col;
begin
  execute 'delete from ' || tab;
  execute q;
end
$$;
