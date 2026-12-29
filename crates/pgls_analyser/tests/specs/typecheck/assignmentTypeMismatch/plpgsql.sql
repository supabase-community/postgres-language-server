-- Values of PL/pgSQL assignments, defaults, INTO and FOR loops whose conversion through text certainly fails.
create function typecheck_plpgsql_assign(done boolean, n int) returns int language plpgsql as $$
declare
  -- expect_lint/assignmentTypeMismatch
  since int := current_date;
  arr int[];
  m int;
begin
  -- expect_lint/assignmentTypeMismatch
  m := done;
  -- expect_lint/assignmentTypeMismatch
  m := row(1, 2);
  -- expect_lint/assignmentTypeMismatch
  arr := n;
  begin
    -- expect_lint/assignmentTypeMismatch
    select true, 1 into m, n;
  exception when others then
    -- expect_lint/assignmentTypeMismatch
    m := gen_random_uuid();
  end;
  -- expect_lint/assignmentTypeMismatch
  for m in select array[1, 2] loop
    null;
  end loop;
  return m;
end
$$;

-- expect_lint/assignmentTypeMismatch
create function typecheck_plpgsql_quoted(done boolean) returns int language plpgsql as '
declare
  m int;
begin
  m := done;
  return m;
end';

do $$
declare
  flag boolean;
begin
  -- expect_lint/assignmentTypeMismatch
  flag := row(true);
end
$$;
