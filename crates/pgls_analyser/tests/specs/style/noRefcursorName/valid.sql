-- Cursor variables left NULL or set from other cursor variables, and names in variables of other
-- types.
-- expect_no_diagnostics
create function f() returns refcursor language plpgsql as $$
declare
  c cursor for select 1;
  curs refcursor;
  other refcursor := null;
  name text := 'mycursor';
begin
  curs := null;
  open c;
  curs := c;
  other := curs;
  return curs;
end
$$;

create function g() returns text language plpgsql as $$
begin
  return 'mycursor';
end
$$;
