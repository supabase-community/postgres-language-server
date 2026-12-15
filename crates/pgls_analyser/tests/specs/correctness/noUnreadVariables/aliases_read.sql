-- expect_no_diagnostics
create function check_slot_read() returns trigger language plpgsql as $$
declare
  found_rec record;
  ps alias for new;
begin
  select into found_rec * from pg_class where relname = ps.relname;
  raise notice '%', found_rec;
  return ps;
end
$$;
