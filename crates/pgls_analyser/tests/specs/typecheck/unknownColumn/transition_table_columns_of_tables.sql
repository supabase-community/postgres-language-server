-- expect_no_diagnostics
-- The triggers of the function are on different tables, so the columns of new_rows aren't known.
create table events (a int);
create table orders (b int);
create function rows_added() returns trigger language plpgsql as $$
begin
  perform c from new_rows;
  return null;
end
$$;
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function rows_added();
create trigger orders_added after insert on orders
  referencing new table as new_rows for each statement execute function rows_added();
