-- PL/pgSQL assignments that have an assignment cast, convert through text that may parse, or whose types aren't certain.
-- expect_no_diagnostics
create type typecheck_pair as (a int, b int);

create function typecheck_plpgsql_valid(n int, d numeric, p typecheck_pair) returns int language plpgsql as $$
declare
  m int := 1.5;
  t text := n;
  b boolean;
  x numeric := current_date;
  arr int[];
  r record;
  pair typecheck_pair;
  v varchar;
begin
  m := d;
  m := '42';
  b := n;
  arr[1] := true;
  r := row(1);
  pair := row(1, 2);
  p := pair;
  m := v;
  select 1, 'a' into m, t;
  select * into p from (select 1, 2) as s;
  for m in select n loop
    null;
  end loop;
  return m;
end
$$;
