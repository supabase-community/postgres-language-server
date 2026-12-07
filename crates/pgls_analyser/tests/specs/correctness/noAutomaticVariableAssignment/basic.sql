-- expect_lint/noAutomaticVariableAssignment
create function sum_odd(n int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  for i in 1..n loop
    total := total + i;
    i := i + 1;
  end loop;
  return total;
end
$$;
