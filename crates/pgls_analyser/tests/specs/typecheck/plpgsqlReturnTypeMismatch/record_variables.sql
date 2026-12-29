-- A variable declared record has the type of the row assigned to it before the RETURN in the
-- same list of statements.
create type two_int8s as (q1 int8, q2 int8);

create function retc_types(int) returns two_int8s language plpgsql as $$
declare r record;
begin
  r := row($1, 1);
  -- expect_lint/plpgsqlReturnTypeMismatch
  return r;
end $$;

create function retc_count(int) returns two_int8s language plpgsql as $$
declare r record;
begin
  r := row($1::int8, 1::int8, 42);
  raise notice 'r = %', r;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return r;
end $$;

create function retc_next() returns setof two_int8s language plpgsql as $$
declare r record;
begin
  r := row(1, 2);
  -- expect_lint/plpgsqlReturnTypeMismatch
  return next r;
end $$;
