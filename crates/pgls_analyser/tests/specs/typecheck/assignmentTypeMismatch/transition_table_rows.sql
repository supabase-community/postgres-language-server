-- A transition table has the columns of the table of the trigger, with their types.
-- expect_lint/assignmentTypeMismatch
create table orders (id int, created date);
create function orders_added() returns trigger language plpgsql as $$
declare
  n int;
begin
  select created into n from new_orders limit 1;
  return null;
end
$$;
create trigger orders_added after insert on orders
  referencing new table as new_orders for each statement execute function orders_added();
