-- The schema the demos run against: a throwaway database that `record.sh` starts.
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
  status text not null default 'pending',
  created_at timestamptz not null default now()
);

comment on table public.orders is 'Orders placed by users.';
