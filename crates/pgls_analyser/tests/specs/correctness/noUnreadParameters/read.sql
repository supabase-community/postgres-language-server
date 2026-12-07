-- expect_no_diagnostics
create function f(a int, b int[]) returns int language plpgsql as $$
begin
  a := a + 1;
  b[a] := 0;
  return a + b[1];
end
$$;

-- Never used: noUnusedParameters reports it.
create function g(a int) returns int language plpgsql as $$
begin
  return 0;
end
$$;
