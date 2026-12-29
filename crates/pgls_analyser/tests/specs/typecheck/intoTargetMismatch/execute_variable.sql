-- A variable whose value is certainly SQL that returns more columns than the variables of INTO.
create function f(out lo int, out hi int) language plpgsql as $$
declare
  sql text;
begin
  -- expect_lint/intoTargetMismatch
  sql := 'select 1';
  execute sql into lo, hi;
end
$$;
