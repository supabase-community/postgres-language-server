-- The USING values that a variable whose value is certainly a constant never reads.
create function f(a int, b int) returns void language plpgsql as $$
declare
  sql constant text := 'select $1';
begin
  -- expect_lint/noUnusedExecuteParameters
  execute sql using a, b;
end
$$;
