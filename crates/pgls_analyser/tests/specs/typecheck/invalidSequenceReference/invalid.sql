create table orders (id int8 primary key, total numeric);
create table "Orders" (id int8);
create view order_totals as select id, total from orders;
create sequence orders_id_seq;
create index orders_total_idx on orders (total);
create type order_line as (id int8, quantity int4);

-- expect_lint/invalidSequenceReference
select nextval('orders');

-- expect_lint/invalidSequenceReference
select currval('public.orders'::regclass);

-- expect_lint/invalidSequenceReference
select setval('order_totals', 1, false);

-- expect_lint/invalidSequenceReference
select nextval('"Orders"');

-- Text casts to regclass when the call runs.
-- expect_lint/invalidSequenceReference
select nextval('orders'::text);

-- expect_lint/invalidSequenceReference
select setval('orders'::character varying, 1);

-- expect_lint/invalidSequenceReference
select currval('public.orders'::text::regclass);

-- expect_lint/invalidSequenceReference
select nextval('orders_total_idx');

-- expect_lint/invalidSequenceReference
select nextval('public.order_line'::regclass);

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
