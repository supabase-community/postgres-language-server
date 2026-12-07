-- An alias reads the variable it names, not every variable.
-- expect_lint/noUnusedVariables
create function aliases(int) returns int language plpgsql as $$
declare
  a alias for $1;
  b int;
begin
  return a + 1;
end
$$;
