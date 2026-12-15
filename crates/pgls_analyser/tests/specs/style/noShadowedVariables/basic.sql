-- expect_lint/noShadowedVariables
create function count_items() returns int language plpgsql as $$
declare
  total int := 0;
begin
  declare
    total int := 1;
  begin
    total := total + 1;
  end;
  return total;
end
$$;
