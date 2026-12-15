-- expect_lint/noShadowedVariables
do $$
declare x int;
begin
  declare x text; begin null; end;
end
$$;
