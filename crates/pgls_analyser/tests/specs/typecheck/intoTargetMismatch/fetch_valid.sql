-- FETCH into a variable per column, into a record, and of cursors whose query isn't certain:
-- unbound ones, and a bound one assigned another portal.
-- expect_no_diagnostics
create function typecheck_fetch_valid(other refcursor) returns int language plpgsql as $$
declare
  a int;
  b int;
  r record;
  c cursor for select 1, 2;
  u refcursor;
  p cursor for select 1;
begin
  open c;
  fetch c into a, b;
  fetch c into r;
  open u for select 1;
  fetch u into a, b;
  p := other;
  fetch p into a, b;
  return a;
end
$$;
