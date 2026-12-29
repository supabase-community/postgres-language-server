-- A row returned from a function that returns a number fails, unless it is NULL.
-- expect_lint/assignmentTypeMismatch
-- expect_lint/assignmentTypeMismatch
create type compostype as (x int, y varchar);
create or replace function compos() returns int as $$
declare
  v compostype;
begin
  v := (1, 'hello');
  return v;
end;
$$ language plpgsql;
create or replace function compos2() returns int as $$
begin
  return (1, 'hello')::compostype;
end;
$$ language plpgsql;
