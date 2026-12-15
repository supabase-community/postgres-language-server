select u.email, order_total(u.id, now() - interval '30 days')
from users u
where u.name = 'Ada';

select id, emial from users;

create function ship(order_id bigint) returns void
language plpgsql
as $$
declare
  shipped_at timestamptz;
begin
  update orders set status = 'shipped' where id = order_id;
end;
$$;

SELECT u.email,COUNT(*) AS shipped FROM users u JOIN orders o ON o.user_id=u.id WHERE o.status='shipped' GROUP BY u.email;
