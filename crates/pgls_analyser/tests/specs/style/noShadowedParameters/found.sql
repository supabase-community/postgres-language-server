-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- The columns of RETURNS TABLE are parameters, and PL/pgSQL's FOUND shadows one named found.
create function pairs() returns table (i int, j int, found boolean) language plpgsql as $$
begin
  for i in 1..10 loop
    for j in 1..10 loop
      return next;
    end loop;
  end loop;
end
$$;
