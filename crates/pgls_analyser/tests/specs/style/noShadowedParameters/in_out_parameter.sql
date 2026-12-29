create function f(in out total int) language plpgsql as $$
declare
  -- expect_lint/noShadowedParameters
  total int;
begin
  total := 1;
end $$;
