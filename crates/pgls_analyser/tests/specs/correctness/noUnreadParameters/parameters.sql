-- expect_lint/noUnreadParameters
-- expect_lint/noUnreadParameters
-- expect_lint/noUnreadParameters
-- expect_lint/noUnreadParameters
-- expect_lint/noUnreadParameters
-- By :=, INTO, a FOR loop over a query, and in a quoted body. Like plpgsql_check, an
-- assignment to an element doesn't read the array.
create function f(a int, b int, c int, d int[]) returns void language plpgsql as $$
begin
  a := 1;
  d[1] := 0;
  select 2 into b;
  for c in select 3 loop
  end loop;
end
$$;

-- An INOUT parameter of a procedure may only return a value.
create procedure p(inout a int, b int) language plpgsql as 'begin a := 1; b := 2; end';

-- An INOUT parameter of a function is read by the RETURN that PL/pgSQL adds.
create function g(inout a int) language plpgsql as $$
begin
  a := 1;
end
$$;
