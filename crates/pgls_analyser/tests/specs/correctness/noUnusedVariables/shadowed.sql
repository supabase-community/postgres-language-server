-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- A variable of the same name in an inner block is another variable.
create function f() returns void language plpgsql as $$
declare
  x int;
begin
  declare
    x int;
  begin
  end;
end
$$;
