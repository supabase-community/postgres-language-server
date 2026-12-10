-- The record of a FOR loop over a cursor is declared by the loop.
-- expect_no_diagnostics
do $$
declare
  c cursor for select 1;
begin
  for r in c loop
    raise notice 'row';
  end loop;
end
$$;
