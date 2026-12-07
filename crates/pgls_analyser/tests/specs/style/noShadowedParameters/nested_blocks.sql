-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- expect_lint/noShadowedParameters
-- The variables of blocks, of integer FOR loops, of exception handlers' blocks and the arguments
-- of cursors, for every kind of parameter.
create function f(a int, out b int, inout c int) language plpgsql as $$
declare
  a int := 1;
  cur cursor (c int) for select c;
begin
  declare
    b int;
  begin
    for c in 1..2 loop
      null;
    end loop;
  end;
exception when others then
  declare
    a text;
  begin
    null;
  end;
end
$$;
