-- The $n of constant dynamic SQL have the types of the values of USING that read NEW and OLD,
-- rows of the table of the function's triggers.
create table orders (id int, total numeric, created date);
create function orders_check() returns trigger language plpgsql as $$
declare
  x bool;
begin
  -- expect_lint/operatorTypeMismatch
  execute 'select $1 = $2' using new.created, new.id into x;
  execute 'select $1 = $2' using new.id, old.total into x;
  return new;
end
$$;
create trigger orders_check before update on orders for each row execute function orders_check();
