-- NEW is a row of the table of the trigger, so its fields have the types of the columns.
-- expect_lint/assignmentTypeMismatch
create table orders (id int, total numeric, created date);
create function orders_touch() returns trigger language plpgsql as $$
begin
  new.id := now() > now();
  return new;
end
$$;
create trigger orders_touch before update on orders for each row execute function orders_touch();
