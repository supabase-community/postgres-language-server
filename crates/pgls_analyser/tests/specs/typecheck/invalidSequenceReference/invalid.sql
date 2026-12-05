create table orders (id int8 primary key, total numeric);
create table "Orders" (id int8);
create view order_totals as select id, total from orders;
create sequence orders_id_seq;

-- expect_lint/invalidSequenceReference
select nextval('orders');

-- expect_lint/invalidSequenceReference
select currval('public.orders'::regclass);

-- expect_lint/invalidSequenceReference
select setval('order_totals', 1, false);

-- expect_lint/invalidSequenceReference
select nextval('"Orders"');

-- expect_lint/invalidSequenceReference
create table items (id int8 default nextval('orders'));

create function next_order_id() returns int8 language plpgsql as $$
declare
  -- expect_lint/invalidSequenceReference
  first_id int8 := nextval('orders');
begin
  begin
    -- expect_lint/invalidSequenceReference
    return nextval('orders');
  exception when others then
    -- expect_lint/invalidSequenceReference
    return currval('orders');
  end;
end $$;

-- expect_lint/invalidSequenceReference
create function next_id() returns int8 language sql as 'select nextval(''orders'')';
