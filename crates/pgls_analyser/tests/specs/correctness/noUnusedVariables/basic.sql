-- expect_lint/noUnusedVariables
create function total(a int, b int) returns int language plpgsql as $$
declare
  result int;
begin
  return a + b;
end
$$;
