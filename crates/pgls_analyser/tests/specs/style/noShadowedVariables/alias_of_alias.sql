-- expect_lint/noShadowedVariables
-- An alias shadows an alias of an enclosing block.
create function count_items(n int, m int) returns int language plpgsql as $$
declare
  total alias for n;
begin
  declare
    total alias for m;
  begin
    return total;
  end;
end
$$;
