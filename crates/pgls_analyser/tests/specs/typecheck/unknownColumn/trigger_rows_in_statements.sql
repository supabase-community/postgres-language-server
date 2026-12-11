-- expect_no_diagnostics
-- Without a known trigger, or with triggers on two tables, the fields of NEW and OLD aren't
-- known in the statements of the body.
create table orders (id int, total numeric);
create table invoices (id int, amount numeric);
create table audit (n numeric);
create function no_trigger() returns trigger language plpgsql as $$
begin
  insert into audit values (new.nothing);
  return new;
end
$$;

create function any_audit() returns trigger language plpgsql as $$
begin
  insert into audit values (new.total);
  return new;
end
$$;
create trigger t1 after update on orders for each row execute function any_audit();
create trigger t2 after update on invoices for each row execute function any_audit();
