-- Values of the variable's type, binary coercible to it, constants, and conversions that certainly fail.
-- catalog: builtin
-- expect_no_diagnostics
create function performance_casts_valid(n int, v varchar, flag boolean) returns text language plpgsql as $$
declare
  total numeric := 0;
  t text := v;
  m int;
begin
  total := 1;
  total := total + 1;
  m := n + 1;
  t := v;
  m := flag;
  select 1::numeric into total;
  return t;
end
$$;
