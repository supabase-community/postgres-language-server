create function compare(n int4, d date) returns bool language plpgsql as $$
declare
  ok bool := n > 0;
begin
  -- expect_lint/operatorTypeMismatch
  return n = d;
end $$;
