-- A trigger that the file drops before the function doesn't run it, so its transition tables
-- aren't those of the function.
create table events (a int);
create function events_added() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create trigger events_added after insert on events
  referencing new table as new_rows for each statement execute function events_added();
drop trigger events_added on public.events;
create trigger events_counted after insert on events
  for each statement execute function events_added();
create or replace function events_added() returns trigger language plpgsql as $$
begin
  -- expect_lint/unknownRelation
  perform count(*) from new_rows;
  return null;
end
$$;

-- A drop in a function body only runs when the function is called.
create table logs (a int);
create function logs_added() returns trigger language plpgsql as $$
begin
  return null;
end
$$;
create trigger logs_added after insert on logs
  referencing new table as new_rows for each statement execute function logs_added();
create function drop_logs_added() returns void language plpgsql as $$
begin
  drop trigger logs_added on logs;
end
$$;
create trigger logs_counted after insert on logs
  for each statement execute function logs_added();
create or replace function logs_added() returns trigger language plpgsql as $$
begin
  perform count(*) from new_rows;
  return null;
end
$$;
