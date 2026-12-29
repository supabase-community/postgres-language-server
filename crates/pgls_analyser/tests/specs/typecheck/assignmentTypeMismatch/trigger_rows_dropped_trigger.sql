-- A trigger that the file drops before the function doesn't run it: NEW and OLD are rows of the
-- table of the other triggers.
create table orders (id int, total numeric, created date);
create table invoices (id int, created int);
create table audit (n int, at date);
create function orders_audit() returns trigger language plpgsql as $$
begin
  return new;
end
$$;
create trigger invoices_audit after update on invoices for each row execute function orders_audit();
drop trigger invoices_audit on invoices;
create or replace function orders_audit() returns trigger language plpgsql as $$
begin
  -- expect_lint/assignmentTypeMismatch
  insert into audit values (new.created, new.created);
  return new;
end
$$;
create trigger orders_audit after update on orders for each row execute function orders_audit();

-- Dropped after the function: it may run the function before.
create function any_audit() returns trigger language plpgsql as $$
begin
  insert into audit values (new.created, null);
  return new;
end
$$;
create trigger t1 after update on orders for each row execute function any_audit();
create trigger t2 after update on invoices for each row execute function any_audit();
drop trigger t2 on invoices;

-- Renamed before the drop, which then drops nothing.
create function renamed_audit() returns trigger language plpgsql as $$
begin
  return new;
end
$$;
create trigger r2 after update on invoices for each row execute function renamed_audit();
alter trigger r2 on invoices rename to r3;
drop trigger if exists r2 on invoices;
create or replace function renamed_audit() returns trigger language plpgsql as $$
begin
  insert into audit values (new.created, null);
  return new;
end
$$;
create trigger r1 after update on orders for each row execute function renamed_audit();
