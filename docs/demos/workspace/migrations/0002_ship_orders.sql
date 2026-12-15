set lock_timeout = '2s';

create index orders_status_idx on orders (status);

select id, emial from users where name = 'Ada';
