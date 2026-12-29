-- Dropping a table drops its triggers, so their transition tables aren't those of a function
-- created after the drop.
create table events (a int);
create table logs (a int);
create function events_added() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function events_added();
drop table events;
create table events (a int);
create trigger logs_counted after insert on logs
  for each statement execute function events_added();
create or replace function events_added() returns trigger language plpgsql as $$
begin
  -- expect_lint/unknownRelation
  perform count(*) from new_rows;
  return null;
end
$$;

-- Renamed before a table of its old name is dropped: the trigger stays on the renamed table.
create table jobs (a int);
create table runs (a int);
create function jobs_added() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create trigger jobs_added after insert on jobs
  referencing new table as new_rows for each statement execute function jobs_added();
alter table jobs rename to old_jobs;
create table jobs (a int);
drop table jobs;
create trigger runs_counted after insert on runs
  for each statement execute function jobs_added();
create or replace function jobs_added() returns trigger language plpgsql as $$
begin
  perform count(*) from new_rows;
  return null;
end
$$;
