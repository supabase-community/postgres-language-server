-- expect_lint/noUnreachableCode
create function user_email(u auth.users, roles app_role[]) returns setof auth.users language plpgsql as $$
declare
  v auth.users;
  granted app_role[] := roles;
begin
  select * into v from auth.users where id = u.id;
  return next v;
  return;
  raise notice 'unreachable';
end
$$;
