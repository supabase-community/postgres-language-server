-- Columns of constant dynamic SQL whose conversion to the variables of its INTO certainly fails.
create function typecheck_assign_execute() returns int language plpgsql as $$
declare
  m int;
  d date;
begin
  -- expect_lint/assignmentTypeMismatch
  execute 'select true' into m;
  -- expect_lint/assignmentTypeMismatch
  execute 'select current_date, current_date' into d, m;
  execute 'select 1' into m;
  -- Only constant dynamic SQL is checked.
  execute 'select ' || 'true' into m;
  return m;
end
$$;
