-- expect_no_diagnostics
-- Other names, a quoted name that differs in case, and variables of a DO block, which has no
-- parameters.
create function add_tax(amount numeric, "Rate" numeric) returns numeric language plpgsql as $$
declare
  taxed numeric := amount * 1.2;
  rate numeric := "Rate";
begin
  return taxed * rate;
end
$$;

do $$
declare
  amount numeric := 1;
begin
  declare
    found_any boolean;
  begin
    null;
  end;
end
$$;

-- A SQL function has no variables.
create function plus_one(a int) returns int language sql as $$ select a + 1 $$;
