-- An operator the file creates has the volatility of its function.
create function same_id(a int, b int) returns bool immutable language sql as 'select a = b';
create operator <~~> (leftarg = int, rightarg = int, function = same_id);
-- expect_lint/preferLowerVolatility
create function matches(a int, b int) returns bool language plpgsql as $$
begin
  return a <~~> b;
end $$;

-- An operator whose function is volatile keeps the function that uses it volatile.
create function coin(a int, b int) returns bool language sql as 'select random() > 0.5';
create operator <~?> (leftarg = int, rightarg = int, function = coin);
create function maybe(a int, b int) returns bool language plpgsql as $$
begin
  return a <~?> b;
end $$;
