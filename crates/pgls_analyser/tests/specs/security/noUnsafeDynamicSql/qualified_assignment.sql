-- A variable or parameter can be assigned by its qualified name, and a quoted name can have a dot.
create function a(tab text) returns void language plpgsql as $$
<<blk>>
declare
  q text;
  "a.b" text;
begin
  blk.q := 'select ' || tab;
  -- expect_lint/noUnsafeDynamicSql
  execute q;
  "a.b" := 'select ' || tab;
  -- expect_lint/noUnsafeDynamicSql
  execute "a.b";
  a.tab := lower(tab);
  -- expect_lint/noUnsafeDynamicSql
  execute 'select ' || tab;
  a.tab := quote_ident(tab);
  execute 'select ' || tab;
end $$;
