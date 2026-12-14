-- Without a known trigger, NEW and OLD are rows of the table that plpgsql_check's in-comment
-- option relid names.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table orders (id int, total numeric);
create table invoices (id int, amount numeric);
create function orders_touch() returns trigger language plpgsql as $$
-- @plpgsql_check_options: relid = public.orders
begin
  if new.totl > old.total then
    raise notice 'more';
  end if;
  insert into audit select old.idd;
  return new;
end
$$;

-- A known trigger wins over relid.
create function invoices_touch() returns trigger language plpgsql as $$
-- @plpgsql_check_options: relid = orders
begin
  new.amount := 0;
  return new;
end
$$;
create trigger invoices_touch before update on invoices for each row execute function invoices_touch();

-- A relid that names no table gives nothing.
create function missing_touch() returns trigger language plpgsql as $$
-- @plpgsql_check_options: relid = missing
begin
  new.anything := 0;
  return new;
end
$$;
