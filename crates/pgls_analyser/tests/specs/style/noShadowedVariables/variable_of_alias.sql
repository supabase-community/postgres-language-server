-- expect_lint/noShadowedVariables
-- A variable shadows an alias of an enclosing block.
create function count_items(n int) returns int language plpgsql as $$
declare
  total alias for n;
begin
  declare
    total int := 1;
  begin
    return total;
  end;
end
$$;
