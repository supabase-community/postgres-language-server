-- Expressions without a label, the named arguments of a cursor, which PL/pgSQL writes with
-- labels, and queries, which noQueryInExpression reports.
-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
declare
  v int := a::int;
  r record;
  c cursor (k int) for select k;
begin
  v := (a + 1) * 2;
  if v = 10 and a > 0 then
    raise notice '%', v;
  end if;
  open c(k := 1);
  close c;
  for r in c(k := 2) loop
    null;
  end loop;
  v := count(*) n from pg_class;
  select 1 as one into v;
  case v when 1, 2 then null; else null; end case;
  return v;
end
$$;
