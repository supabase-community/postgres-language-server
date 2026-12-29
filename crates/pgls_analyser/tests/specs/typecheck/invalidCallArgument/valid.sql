-- CALL arguments for output parameters that are variables or parameters of the parameter's type.
-- expect_no_diagnostics
create procedure typecheck_split_v(in total int, out quotient int, inout remainder int) language plpgsql as $$
begin
  quotient := total / 2;
  remainder := total % 2;
end
$$;

create procedure typecheck_echo(inout value anyelement) language plpgsql as $$
begin
  null;
end
$$;

create function typecheck_call_v(n int, inout m int) language plpgsql as $$
declare
  q int;
  r int;
  t text;
begin
  call typecheck_split_v(n + 1, q, r);
  call typecheck_split_v(remainder => r, quotient => q, total => 1);
  call typecheck_split_v(n, q, m);
  call typecheck_split_v(n, $2, r);
  call typecheck_echo(t);
end
$$;

-- A CALL outside PL/pgSQL passes nothing back.
call typecheck_split_v(1, null, 2);
