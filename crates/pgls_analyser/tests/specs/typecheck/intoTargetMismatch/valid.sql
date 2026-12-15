-- Queries that return a column for each variable, into a record, or whose columns aren't known.
-- expect_no_diagnostics
create table typecheck_into_valid (id int, name text);

create function typecheck_into_valid_f(p typecheck_into_valid, out lo int, out hi int) language plpgsql as $$
declare
  r record;
  row_var typecheck_into_valid;
  rowtype_var typecheck_into_valid%rowtype;
begin
  select * into rowtype_var from typecheck_into_valid;
  select * into p from typecheck_into_valid;
  for rowtype_var in select * from typecheck_into_valid loop
    null;
  end loop;
  select 1, 2 into lo, hi;
  select * into r from typecheck_into_valid;
  select id, name into row_var from typecheck_into_valid;
  select * into lo, hi from typecheck_into_unknown;
  for lo, hi in select id, id from typecheck_into_valid loop
    null;
  end loop;
  for r in select * from typecheck_into_valid loop
    null;
  end loop;
end
$$;
