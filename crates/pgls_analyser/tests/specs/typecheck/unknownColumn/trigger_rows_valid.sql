-- expect_no_diagnostics
create table orders (id int, total numeric, updated_at timestamptz);
create table invoices (id int, amount numeric);
-- Every field exists.
create function orders_touch() returns trigger language plpgsql as $$
begin
  new.updated_at := now();
  return new;
end
$$;
create trigger orders_touch before update on orders for each row execute function orders_touch();

-- Triggers on two tables: only what is wrong for both would be certain.
create function any_touch() returns trigger language plpgsql as $$
begin
  if new.total > 0 then
    return new;
  end if;
  return new;
end
$$;
create trigger t1 before update on orders for each row execute function any_touch();
create trigger t2 before update on invoices for each row execute function any_touch();

-- A trigger for each statement, where NEW is NULL.
create function stmt_touch() returns trigger language plpgsql as $$
begin
  raise notice '%', new.nothing;
  return null;
end
$$;
create trigger t3 after update on orders for each statement execute function stmt_touch();

-- A FROM item named new.
create function from_new() returns trigger language plpgsql as $$
begin
  perform new.amount from invoices as new;
  return null;
end
$$;
create trigger t4 after update on orders for each row execute function from_new();
