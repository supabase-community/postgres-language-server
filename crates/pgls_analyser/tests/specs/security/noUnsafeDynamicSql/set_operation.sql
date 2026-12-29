-- The row of a set operation can come from any of its queries: it is reported if none may be safe.
create function app.un() returns void language plpgsql as $$
declare q text;
begin
  select quote_ident(t.name) into q from app.t t union all select 'x';
  execute q;
  select t.name into q from app.t t union all select 'x';
  execute q;
  select t.name into q from app.t t union all (select u.name from app.u u union select null);
  -- expect_lint/noUnsafeDynamicSql
  execute q;
  select quote_ident(t.name) into q from app.t t union all values ('x');
  execute q;
  -- The rows of EXCEPT come from its left query.
  select t.name into q from app.t t except select 'x';
  -- expect_lint/noUnsafeDynamicSql
  execute q;
end $$;
