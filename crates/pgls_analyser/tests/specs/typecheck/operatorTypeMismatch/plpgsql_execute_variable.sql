-- The $n of a variable whose value is certainly a constant have the types of the values of USING.
create function f(n int4, d date) returns void language plpgsql as $$
declare
  x bool;
  -- expect_lint/operatorTypeMismatch
  q text := 'select $1 = $2';
begin
  execute q using n, d into x;
end $$;
