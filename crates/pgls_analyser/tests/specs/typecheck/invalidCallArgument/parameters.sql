-- Parameters of the function passed to output parameters of another type, by name, as `$n` and
-- through an alias. A variable of the parameter's type that shadows a parameter is fine.
create procedure typecheck_param_widen(in step int, inout total bigint) language plpgsql as $$
begin
  total := total + step;
end
$$;

create function typecheck_param_call(n int, m bigint) returns bigint language plpgsql as $$
declare
  small alias for $1;
begin
  -- expect_lint/invalidCallArgument
  call typecheck_param_widen(1, n);
  -- expect_lint/invalidCallArgument
  call typecheck_param_widen(1, $1);
  -- expect_lint/invalidCallArgument
  call typecheck_param_widen(1, small);
  call typecheck_param_widen(1, m);
  call typecheck_param_widen(1, $2);
  declare
    n bigint := 0;
  begin
    call typecheck_param_widen(1, n);
  end;
  return m;
end
$$;
