-- The table of the triggers is created after the function: NEW and OLD are rows of the table as
-- the triggers see it.
create function orders_touched() returns trigger language plpgsql as $$
begin
  -- expect_lint/unknownColumn
  new.totl := 0;
  new.total := 0;
  return new;
end
$$;
create table orders (id int, total numeric);
create trigger orders_touched before update on orders
  for each row execute function orders_touched();

-- A trigger created before the table fails, so the table isn't that of the function.
create function invoices_touched() returns trigger language plpgsql as $$
begin
  new.totl := 0;
  return new;
end
$$;
create trigger invoices_touched before update on invoices
  for each row execute function invoices_touched();
create table invoices (id int, total numeric);
