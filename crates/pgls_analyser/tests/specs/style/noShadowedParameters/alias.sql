-- expect_lint/noShadowedParameters
-- A name that ALIAS FOR declares shadows the parameter of the same name.
create function add_tax(amount numeric, rate numeric) returns numeric language plpgsql as $$
declare
  amount alias for rate;
begin
  return amount * 1.2;
end
$$;
