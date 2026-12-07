-- CALL arguments for output parameters that aren't variables, or are variables of another type.
create procedure typecheck_split(in total int, out quotient int, inout remainder int) language plpgsql as $$
begin
  quotient := total / 2;
  remainder := total % 2;
end
$$;

create procedure typecheck_widen(inout total bigint) language plpgsql as $$
begin
  total := total * 2;
end
$$;

create function typecheck_call(n int) returns int language plpgsql as $$
declare
  q int;
  r int;
begin
  -- expect_lint/invalidCallArgument
  call typecheck_split(n, 1, r);
  begin
    -- expect_lint/invalidCallArgument
    call typecheck_split(n, q, r + 1);
  exception when others then
    -- expect_lint/invalidCallArgument
    call typecheck_widen(q);
  end;
  -- expect_lint/invalidCallArgument
  call typecheck_split(total => n, quotient => null, remainder => r);
  return q;
end
$$;

do $$
declare
  r int;
begin
  -- expect_lint/invalidCallArgument
  call typecheck_split(1, 2::int, r);
end
$$;
