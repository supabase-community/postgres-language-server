-- expect_lint/noShadowedVariables
-- A name that ALIAS FOR declares shadows a variable of an enclosing block.
create function count_items(n int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  declare
    total alias for n;
  begin
    return total;
  end;
end
$$;
