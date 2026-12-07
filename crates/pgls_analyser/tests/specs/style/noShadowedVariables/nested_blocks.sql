-- expect_lint/noShadowedVariables
-- expect_lint/noShadowedVariables
-- expect_lint/noShadowedVariables
-- expect_lint/noShadowedVariables
-- expect_lint/noShadowedVariables
-- A block's variable, an integer FOR loop's variable, PL/pgSQL's FOUND and an exception handler's
-- SQLERRM, and the argument of a cursor.
create function f() returns int language plpgsql as $$
declare
  total int := 0;
  found boolean;
begin
  <<inner>>
  declare
    total int := 1;
    cur cursor (found boolean) for select found;
  begin
    for total in 1..2 loop
      null;
    end loop;
  end;
  return total;
exception when others then
  declare
    sqlerrm text;
  begin
    return 0;
  end;
end
$$;
