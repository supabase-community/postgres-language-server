-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
-- Assigned by :=, a default, INTO, a FOR loop over a query, OPEN, in nested blocks and handlers.
create function f() returns void language plpgsql as $$
declare
  by_assignment int;
  by_default int := 1;
  by_into int;
  r record;
  c cursor for select 1;
begin
  by_assignment := 1;
  select 1 into by_into;
  for r in select 1 loop
  end loop;
  open c;
  begin
    declare
      in_block text := 'x';
    begin
      null;
    end;
  exception when others then
    declare
      in_handler int;
    begin
      in_handler := 1;
    end;
  end;
end
$$;
