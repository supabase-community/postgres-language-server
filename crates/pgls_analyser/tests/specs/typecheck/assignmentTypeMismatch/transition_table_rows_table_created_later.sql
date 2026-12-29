-- The table of the trigger is created after the function: a transition table has its columns,
-- with their types, as the trigger sees them.
-- expect_lint/assignmentTypeMismatch
create function orders_added() returns trigger language plpgsql as $$
declare
  n int;
begin
  select created into n from new_orders limit 1;
  return null;
end
$$;
create table orders (id int, created date);
create trigger orders_added after insert on orders
  referencing new table as new_orders for each statement execute function orders_added();
