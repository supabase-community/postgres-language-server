-- expect_no_diagnostics
-- server_version_num: 170000
-- Before Postgres 18, RETURNING has no `new`, so `new.b` is the field of NEW.
create table things (a int, b int);
create function things_upd() returns trigger language plpgsql as $$
begin
  update things set a = new.a
    returning new.b into new.b;
  return new;
end
$$;
