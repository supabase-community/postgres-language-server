-- Fields of NEW and of variables of a table's row type have the types of the columns.
create table orders (id int, total numeric, created date);
create function orders_check() returns trigger language plpgsql as $$
declare
  o orders;
  n int;
begin
  select * into o from orders where id = new.id;
  -- expect_lint/assignmentTypeMismatch
  n := new.total > 0;
  -- expect_lint/assignmentTypeMismatch
  n := o.total > 0;
  return new;
end
$$;
create trigger orders_check before update on orders for each row execute function orders_check();
