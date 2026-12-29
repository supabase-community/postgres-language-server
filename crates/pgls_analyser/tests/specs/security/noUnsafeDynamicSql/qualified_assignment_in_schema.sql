-- The name of the function qualifies its parameters, also if the function has a schema.
create function app.a(tab text) returns void language plpgsql as $$
begin
  a.tab := lower(tab);
  -- expect_lint/noUnsafeDynamicSql
  execute 'select ' || tab;
end $$;
