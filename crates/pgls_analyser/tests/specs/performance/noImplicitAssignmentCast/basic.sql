-- Values that PL/pgSQL converts to the type of their variable each time they are assigned.
create function performance_casts(n int, flag boolean) returns int language plpgsql as $$
declare
  -- expect_lint/noImplicitAssignmentCast
  total numeric := n;
  c int;
  b boolean;
begin
  -- expect_lint/noImplicitAssignmentCast
  total := n * 2;
  begin
    -- expect_lint/noImplicitAssignmentCast
    select count(*) into c from pg_class;
  exception when others then
    -- expect_lint/noImplicitAssignmentCast
    b := n;
  end;
  -- expect_lint/noImplicitAssignmentCast
  for c in select count(*) from pg_class loop
    null;
  end loop;
  return c;
end
$$;

create function performance_return(n int) returns numeric language plpgsql as $$
begin
  if n > 0 then
    -- PL/pgSQL casts the result when the function returns, also a constant.
    -- expect_lint/noImplicitAssignmentCast
    return 1;
  end if;
  -- expect_lint/noImplicitAssignmentCast
  return n;
end
$$;

do $$
declare
  t timestamp;
begin
  -- expect_lint/noImplicitAssignmentCast
  t := now();
end
$$;

create function performance_row_count() returns int language plpgsql as $$
declare
  n int;
begin
  perform 1;
  -- ROW_COUNT is a bigint.
  -- expect_lint/noImplicitAssignmentCast
  get diagnostics n = row_count;
  return n;
end
$$;
