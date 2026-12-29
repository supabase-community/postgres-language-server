-- The table of the triggers is created after the function: the fields of NEW have the types of
-- its columns.
create function orders_checked() returns trigger language plpgsql as $$
begin
  -- expect_lint/operatorTypeMismatch
  if new.created > 0 then
    return null;
  end if;
  if new.total > 0 then
    return new;
  end if;
  return null;
end
$$;
create table orders (id int, total numeric, created date);
create trigger orders_checked before update on orders
  for each row execute function orders_checked();
