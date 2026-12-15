-- expect_lint/noCompositeOutParameter
create type point2 as (x int, y int);

create function bounds(out lower point2, out count int) language plpgsql as $$
begin
  lower := row(0, 0);
  count := 0;
end
$$;
