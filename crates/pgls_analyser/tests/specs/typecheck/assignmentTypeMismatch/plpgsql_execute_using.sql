-- The $n of constant dynamic SQL have the types of the values of USING.
create function typecheck_assign_execute_using(flag bool) returns int language plpgsql as $$
declare
  m int;
begin
  -- expect_lint/assignmentTypeMismatch
  execute 'select $1' using flag into m;
  -- expect_lint/assignmentTypeMismatch
  execute 'select $1' using true into m;
  execute 'select $1' using 1 into m;
  return m;
end
$$;
