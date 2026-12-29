-- A transition table has the columns of the table of the function's triggers.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table events (a int, b int);
create function events_added() returns trigger language plpgsql as $$
begin
  perform new_rows.a, b from new_rows;
  perform c from new_rows;
  perform new_rows.c from new_rows;
  return null;
end
$$;
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function events_added();
