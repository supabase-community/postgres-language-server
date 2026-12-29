-- The $n of constant dynamic SQL have the types of the values of USING that read NEW and OLD,
-- rows of the table of the function's triggers.
create table orders (id int, total numeric, created date);
create function orders_check() returns trigger language plpgsql as $$
declare
  n int;
begin
  -- expect_lint/assignmentTypeMismatch
  execute 'select $1' using new.created into n;
  execute 'select $1' using old.id into n;
  return new;
end
$$;
create trigger orders_check before update on orders for each row execute function orders_check();
