-- Without a database, only the built-in functions that return a set are known.
-- catalog: none
create function f(a int[]) returns int language plpgsql as $$
declare x int;
begin
  select unnest(a) into x;
  -- expect_lint/preferAssignment
  select cardinality(a) into x;
  return x;
end $$;
