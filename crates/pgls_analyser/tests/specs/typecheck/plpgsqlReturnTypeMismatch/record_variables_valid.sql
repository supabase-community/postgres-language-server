-- A row of the declared columns, and records whose row isn't certain at the RETURN.
-- expect_no_diagnostics
create type two_int8s as (q1 int8, q2 int8);

create function retc_same(int) returns two_int8s language plpgsql as $$
declare r record;
begin
  r := row($1::int8, 1::int8);
  return r;
end $$;

-- Unassigned, the record returns NULL.
create function retc_branch(int) returns two_int8s language plpgsql as $$
declare r record;
begin
  if $1 > 0 then
    r := row($1, 1);
  end if;
  return r;
end $$;

create function retc_reassigned(int) returns two_int8s language plpgsql as $$
declare r record;
begin
  r := row($1, 1);
  if $1 > 0 then
    select $1::int8, 1::int8 into r;
  end if;
  return r;
end $$;

-- PL/pgSQL converts a row assigned to a variable of a composite type.
create function retc_composite(int) returns two_int8s language plpgsql as $$
declare r two_int8s;
begin
  r := row($1::int8, 1::int8, 42);
  return r;
end $$;
