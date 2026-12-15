-- An integer FOR loop declares its own variable, which hides the one of the same name.
-- expect_lint/noUnusedVariables
create function counts(lo int, hi int) returns setof int language plpgsql as $$
declare
  i int;
begin
  for i in lo .. hi loop
    return next i + 1;
  end loop;
end
$$;
