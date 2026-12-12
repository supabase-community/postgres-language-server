-- The table of the triggers is created after the function: NEW and OLD are rows of the table as
-- the triggers see it, so reading a field it doesn't have fails.
create function orders_checked() returns trigger language plpgsql as $$
begin
  -- expect_lint/unknownColumn
  if new.nosuch > 0 then
    return null;
  end if;
  if new.total > 0 and old.id is not null then
    return new;
  end if;
  return old;
end
$$;
create table orders (id int, total numeric);
create trigger orders_checked before update on orders
  for each row execute function orders_checked();

-- Triggers on two tables: the row isn't known.
create function any_checked() returns trigger language plpgsql as $$
begin
  if new.nosuch > 0 then
    return null;
  end if;
  return new;
end
$$;
create table invoices (id int, nosuch int);
create table payments (id int);
create trigger invoices_checked before update on invoices
  for each row execute function any_checked();
create trigger payments_checked before update on payments
  for each row execute function any_checked();
