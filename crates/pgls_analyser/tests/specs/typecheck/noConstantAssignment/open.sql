-- OPEN stores the name of the new cursor in a NULL variable.
-- expect_lint/noConstantAssignment
-- expect_lint/noConstantAssignment
create function constant_refcursor() returns refcursor language plpgsql as $$
declare
  rc constant refcursor;
begin
  open rc for select 1;
  return rc;
end
$$;

create function constant_refcursor_dynamic() returns refcursor language plpgsql as $$
declare
  rc constant refcursor;
begin
  open rc for execute 'select 1';
  return rc;
end
$$;
