-- Values that PL/pgSQL converts to the type of their variable each time they are assigned.
-- catalog: builtin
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

do $$
declare
  t timestamp;
begin
  -- expect_lint/noImplicitAssignmentCast
  t := now();
end
$$;
