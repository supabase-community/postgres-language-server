-- Fields of NEW and OLD have the types of the columns of the trigger's table in the SQL
-- statements of the body too.
create table orders (id int, total numeric, created date);
create table audit (n int, at date);
create function orders_audit() returns trigger language plpgsql as $$
begin
  -- expect_lint/assignmentTypeMismatch
  insert into audit values (new.created, new.created);
  insert into audit values (old.id, old.created);
  return new;
end
$$;
create trigger orders_audit after update on orders for each row execute function orders_audit();

-- Triggers on two tables: the fields have no type.
create table invoices (id int, created int);
create function any_audit() returns trigger language plpgsql as $$
begin
  insert into audit values (new.created, null);
  return new;
end
$$;
create trigger t1 after update on orders for each row execute function any_audit();
create trigger t2 after update on invoices for each row execute function any_audit();
