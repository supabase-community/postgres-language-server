-- The schema the demos run against: a throwaway database that `record.sh` starts.
create type public.order_status as enum ('pending', 'paid', 'shipped');

create table public.users (
  id bigint primary key generated always as identity,
  email text not null unique,
  name text,
  created_at timestamptz not null default now()
);

create table public.orders (
  id bigint primary key generated always as identity,
  user_id bigint not null references public.users (id),
  total_cents integer not null,
  status public.order_status not null default 'pending',
  created_at timestamptz not null default now()
);

comment on table public.orders is 'Orders placed by users.';

create function public.order_total(customer_id bigint, since timestamptz)
returns bigint
language sql
stable
as $$
  select coalesce(sum(total_cents), 0) from public.orders where user_id = customer_id and created_at >= since
$$;
