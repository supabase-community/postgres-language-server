-- A qualified name reads the outer variable.
-- expect_no_diagnostics
create function counts_outer(lo int, hi int) returns setof int language plpgsql as $$
<<outer_block>>
declare
  i int := 0;
begin
  for i in lo .. hi loop
    return next outer_block.i + 1;
  end loop;
end
$$;
