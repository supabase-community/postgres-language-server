-- An assignment of several rows fails, while the SELECT takes the first one.
create function pairs() returns setof int language sql as 'select 1';
create function f(a int[]) returns int language plpgsql as $$
declare x int;
begin
  select unnest(a) into x;
  select pairs() + 1 into x;
  -- expect_lint/preferAssignment
  select unknown_function(a) into x;
  return x;
end $$;
