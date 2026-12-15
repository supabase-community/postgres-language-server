-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- expect_lint/noUnusedVariables
-- In nested blocks, exception handlers, DO blocks and quoted bodies.
create function f(a int) returns int language plpgsql as $$
declare
  unused_outer int;
begin
  declare
    unused_inner text;
  begin
    return a;
  exception when others then
    declare
      unused_in_handler int;
    begin
      raise notice '%', sqlerrm;
      return 0;
    end;
  end;
end
$$;

do $$
declare
  unused_in_do int;
  -- A cursor that is never opened.
  c cursor for select 1;
begin
  raise notice 'x';
end
$$;

create function g() returns void language plpgsql as 'declare unused_quoted int; begin end';
