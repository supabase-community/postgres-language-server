-- expect_lint/noConstantAssignment
-- An alias of a constant passed to an output parameter.
create procedure double_it(inout x int) language plpgsql as $$
begin
  x := x * 2;
end
$$;

create procedure run() language plpgsql as $$
declare
  base constant int := 21;
  b alias for base;
begin
  call double_it(b);
end
$$;
