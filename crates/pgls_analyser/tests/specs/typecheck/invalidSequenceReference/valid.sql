create table orders (id int8 generated always as identity, total numeric);
create sequence orders_id_seq;
create sequence "Mixed";

-- expect_no_diagnostics
select nextval('orders_id_seq');
select currval('public.orders_id_seq'::regclass);
select setval('"Mixed"', 10);
select nextval(pg_get_serial_sequence('orders', 'id'));

-- Unknown names, OIDs and names that aren't constants.
select nextval('unknown_seq');
select nextval('12345');
select nextval(seq) from (values ('orders')) as v(seq);

create function next_from(seq regclass) returns int8 language plpgsql as $$
begin
  return nextval(seq);
end $$;

-- A function of the user with the name.
create function public.nextval(name text) returns text language sql as 'select name';
select nextval('orders');
