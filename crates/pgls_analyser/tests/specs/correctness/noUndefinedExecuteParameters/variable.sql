-- The $n of a variable whose value is certainly a constant.
create function f(a int) returns void language plpgsql as $$
declare
  sql text;
begin
  sql := 'select $1, $2';
  -- expect_lint/noUndefinedExecuteParameters
  execute sql using a;
end
$$;
