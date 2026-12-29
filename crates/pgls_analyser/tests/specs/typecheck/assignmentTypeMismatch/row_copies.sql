-- A variable declared `x%TYPE` of a row variable has its row type.
create type pair as (x int, y text);
create function pair_copy() returns int language plpgsql as $$
declare
  v pair;
  c v%type;
begin
  c := v;
  -- expect_lint/assignmentTypeMismatch
  return c;
end
$$;
