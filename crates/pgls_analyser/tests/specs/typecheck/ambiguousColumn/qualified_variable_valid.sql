-- expect_no_diagnostics
create table things (a int, b int);
-- Columns take precedence, or the alias isn't a record.
create function pick() returns int language plpgsql as $$
#variable_conflict use_column
declare
  r record;
  n int;
begin
  select 1 as a into r;
  select r.a into n from things as r;
  return n;
end
$$;

create function pick_scalar() returns int language plpgsql as $$
declare
  r int := 1;
  n int;
begin
  select r.a into n from things as r;
  return n + r;
end
$$;
