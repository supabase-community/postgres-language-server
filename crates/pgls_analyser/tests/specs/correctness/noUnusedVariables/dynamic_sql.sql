-- expect_lint/noUnusedVariables
-- The text of dynamic SQL can't read variables, only the expressions of EXECUTE and USING can.
create function f(t text) returns bigint language plpgsql as $$
declare
  in_text int;
  in_using int := 1;
  n bigint;
begin
  execute 'select count(*) from ' || quote_ident(t) || ' where id = in_text' into n using in_using;
  return n;
end
$$;
