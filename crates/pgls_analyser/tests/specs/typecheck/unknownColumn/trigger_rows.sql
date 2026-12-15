-- NEW and OLD are rows of the table of the trigger.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table orders (id int, total numeric, updated_at timestamptz);
create function orders_touch() returns trigger language plpgsql as $$
begin
  new.updatedat := now();
  if new.totl > old.total then
    raise notice 'more';
  end if;
  insert into audit select old.idd;
  return new;
end
$$;
create trigger orders_touch before update on orders for each row execute function orders_touch();
