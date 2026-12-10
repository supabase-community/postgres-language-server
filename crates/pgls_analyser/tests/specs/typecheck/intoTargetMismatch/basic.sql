-- Queries that return more or fewer columns than the variables of their INTO or FOR loop.
create table typecheck_into (id int, name text, created date);

create function typecheck_into_counts(out lo int, out hi int) language plpgsql as $$
declare
  a int;
  b int;
begin
  -- expect_lint/intoTargetMismatch
  select 1 into lo, hi;
  -- expect_lint/intoTargetMismatch
  select 1, 2, 3 into lo, hi;
  begin
    -- expect_lint/intoTargetMismatch
    select * into a, b from typecheck_into;
  exception when others then
    -- expect_lint/intoTargetMismatch
    insert into typecheck_into values (1, 'a', null) returning id into a, b;
  end;
  -- expect_lint/intoTargetMismatch
  for a, b in select id from typecheck_into loop
    null;
  end loop;
end
$$;

do $$
declare
  a int;
begin
  -- expect_lint/intoTargetMismatch
  select 1, 2 into a;
end
$$;
