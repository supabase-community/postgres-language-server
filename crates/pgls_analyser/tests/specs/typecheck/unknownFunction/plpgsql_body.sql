create function is_positive(n int4) returns bool language plpgsql as $$
begin
  return n > 0;
end $$;

create function check_amount(amount int4) returns void language plpgsql as $$
begin
  if is_positive(amount) then
    return;
  end if;
  -- expect_lint/unknownFunction
  if not is_negatif(amount, 0) then
    raise exception 'invalid amount';
  end if;
end $$;
