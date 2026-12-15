create function f(out a int, out b text, out "Mixed" int) language plpgsql as $$
declare
  rec record;
  arr int[];
begin
  select 1, 'x', 2 into a, b, "Mixed";
  select * into rec from t limit 1;
  a := rec.id;
  arr[1] := 3;
  rec.id := arr[1];
  a := count(*) from t where t.id > 0;
  select 1 union all select 2 into a;
  execute 'select 1, 2' into strict a, "Mixed";
  null;
end $$;
