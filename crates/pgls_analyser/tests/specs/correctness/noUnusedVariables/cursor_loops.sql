-- A FOR loop over a cursor declares its own record, which hides the one of the same name.
-- expect_lint/noUnusedVariables
create function cursor_loop() returns void language plpgsql as $$
declare
  c cursor for select 1;
  r record;
begin
  for r in c loop
    raise notice '%', r;
  end loop;
end
$$;
