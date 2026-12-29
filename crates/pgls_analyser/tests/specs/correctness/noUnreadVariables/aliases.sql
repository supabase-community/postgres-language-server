-- An alias reads the variable it names.
-- expect_lint/noUnreadVariables
create function check_slot() returns trigger language plpgsql as $$
declare
  found_rec record;
  ps alias for new;
begin
  select into found_rec * from pg_class where relname = ps.relname;
  return ps;
end
$$;
