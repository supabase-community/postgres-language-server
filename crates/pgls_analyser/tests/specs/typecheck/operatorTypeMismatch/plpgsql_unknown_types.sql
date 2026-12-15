create function compare(u auth.users, roles app_role[], n int4, d date) returns bool language plpgsql as $$
declare
  v auth.users;
  granted app_role[] := roles;
begin
  -- The types of `u`, `v`, `roles` and `granted` are unknown without a catalog.
  if u = v or granted = roles or roles[1] = d then
    return true;
  end if;
  -- expect_lint/operatorTypeMismatch
  return n = d;
end $$;
