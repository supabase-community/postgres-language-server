-- expect_no_diagnostics
-- A constant with the name of the cursor, and a variable that isn't constant.
create function named_refcursor() returns refcursor language plpgsql as $$
declare
  rc constant refcursor := 'my_cursor_name';
  other refcursor;
begin
  open rc for select 1;
  open other for select 2;
  return rc;
end
$$;
