-- The table of the trigger is created after the function: a transition table has its columns as
-- the trigger sees them.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create function events_added() returns trigger language plpgsql as $$
begin
  perform new_rows.a, b from new_rows;
  perform c from new_rows;
  perform new_rows.c from new_rows;
  return null;
end
$$;
create table events (a int, b int);
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function events_added();

-- Changed again after the trigger: its columns aren't known.
create function logs_added() returns trigger language plpgsql as $$
begin
  perform c from new_rows;
  return null;
end
$$;
create table logs (a int);
create trigger logs_added after insert on logs
  referencing new table as new_rows for each statement execute function logs_added();
alter table logs add column c int;
