-- `r.a` is both a field of the record `r` and a column of the table aliased `r`.
-- expect_lint/ambiguousColumn
-- expect_lint/ambiguousColumn
create table things (a int, b int);
create function pick() returns int language plpgsql as $$
declare
  r record;
  n int;
begin
  select 1 as a into r;
  select r.a into n from things as r;
  return n;
end
$$;

-- RETURNING new.* of Postgres 18 in a trigger function, whose NEW is a record.
create function things_upd() returns trigger language plpgsql as $$
begin
  update things set a = new.a
    returning new.b into new.b;
  return new;
end
$$;
