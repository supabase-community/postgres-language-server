create table orders (id int8 generated always as identity, total numeric);
create sequence orders_id_seq;
create sequence "Mixed";
create index orders_total_idx on orders (total);

-- expect_no_diagnostics
select nextval('orders_id_seq');
select currval('public.orders_id_seq'::regclass);
select setval('"Mixed"', 10);
select nextval(pg_get_serial_sequence('orders', 'id'));
select nextval('orders_id_seq'::text);
select currval('public.orders_id_seq'::varchar);

-- Unknown names, OIDs and names that aren't constants.
select nextval('unknown_seq');
select nextval('12345');
select nextval(seq) from (values ('orders')) as v(seq);
select nextval('unknown_seq'::text);
select nextval('unknown_idx'::varchar);
select nextval(seq::text) from (values ('orders')) as v(seq);
select nextval(seq || '_total_idx') from (values ('orders')) as v(seq);

-- A cast to varchar(n) can cut the name off.
select nextval('orders_total_idx'::varchar(6));

create function next_from(seq regclass) returns int8 language plpgsql as $$
begin
  return nextval(seq);
end $$;

-- A function of the user with the name.
create function public.nextval(name text) returns text language sql as 'select name';
select nextval('orders');
