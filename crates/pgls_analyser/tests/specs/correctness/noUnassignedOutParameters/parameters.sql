-- expect_lint/noUnassignedOutParameters
-- expect_lint/noUnassignedOutParameters
-- expect_lint/noUnassignedOutParameters
-- expect_lint/noUnassignedOutParameters
-- expect_lint/noUnassignedOutParameters
-- The only OUT parameter, INOUT and TABLE parameters, OUT parameters of a procedure.
create function f(out a int) language plpgsql as $$
begin
end
$$;

create function g(inout a int, out b int) language plpgsql as $$
begin
end
$$;

create function h() returns table (a int, b text) language plpgsql as $$
begin
  a := 1;
  return next;
end
$$;

create procedure p(out a int) language plpgsql as 'begin null; end';
