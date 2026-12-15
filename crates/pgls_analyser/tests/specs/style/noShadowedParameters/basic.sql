-- expect_lint/noShadowedParameters
create function add_tax(amount numeric) returns numeric language plpgsql as $$
declare
  amount numeric := 0;
begin
  return amount * 1.2;
end
$$;
