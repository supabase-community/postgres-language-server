-- The table of the triggers is created after the function: the fields of NEW have the types of
-- its columns.
create function orders_checked() returns trigger language plpgsql as $$
declare
  n int;
begin
  -- expect_lint/assignmentTypeMismatch
  n := new.created;
  n := new.id;
  return new;
end
$$;
create table orders (id int, total numeric, created date);
create trigger orders_checked before update on orders
  for each row execute function orders_checked();
