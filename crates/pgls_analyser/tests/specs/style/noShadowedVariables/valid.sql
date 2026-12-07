-- expect_no_diagnostics
-- Blocks side by side, names that differ in case, parameters (see noShadowedParameters) and
-- the SQLSTATE and SQLERRM of nested exception handlers, which PL/pgSQL declares itself.
create function f(a int) returns int language plpgsql as $$
declare
  "X" int;
  a int;
begin
  declare x int; begin null; end;
  declare x int; begin null; end;
  for i in 1..2 loop null; end loop;
  for i in 1..2 loop null; end loop;
  return 1;
exception when others then
  begin
    null;
  exception when others then
    raise notice '%', sqlerrm;
  end;
  return 0;
end
$$;

-- The query of a cursor only sees the variables declared before it, so its argument shadows
-- none declared after it.
create function g() returns int language plpgsql as $$
declare
  c cursor (n int) for select n;
  n int := 1;
begin
  return n;
end
$$;
