-- CREATE OR REPLACE TRIGGER replaces the trigger of its name on the table, so the transition
-- tables of the trigger it replaces aren't those of a function created after it.
create table events (a int);
create function events_added() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create function events_counted() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function events_added();
create or replace trigger events_added after insert on events
  for each statement execute function events_counted();
create trigger events_logged after insert on events
  for each statement execute function events_added();
create or replace function events_added() returns trigger language plpgsql as $$
begin
  -- expect_lint/unknownRelation
  perform count(*) from new_rows;
  return null;
end
$$;

-- Replaced after the function: the trigger may run the function before.
create table logs (a int);
create function logs_added() returns trigger language plpgsql as $$
begin
  perform count(*) from new_rows;
  return null;
end
$$;
create trigger logs_added after insert on logs
  referencing new table as new_rows for each statement execute function logs_added();
create or replace trigger logs_added after insert on logs
  for each statement execute function logs_added();
