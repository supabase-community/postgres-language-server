-- Constant dynamic SQL that returns more or fewer columns than the variables of its INTO or FOR loop.
create function typecheck_into_execute(out lo int, out hi int) language plpgsql as $$
begin
  -- expect_lint/intoTargetMismatch
  execute 'select 1' into lo, hi;
  -- expect_lint/intoTargetMismatch
  for lo, hi in execute 'select 1, 2, 3' loop
    null;
  end loop;
  execute 'select 1, 2' into lo, hi;
  -- Only constant dynamic SQL is checked.
  execute 'select ' || '1' into lo, hi;
end
$$;
