-- The function's triggers name their transition tables, so a relation of another name is the
-- table of the catalog.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table t (a int);
create table events (a int, b int);
create function events_changed() returns trigger language plpgsql as $$
begin
  perform t.b from t;
  perform c from events;
  perform events.c from events;
  return null;
end
$$;
create trigger events_changed after insert on events
  referencing new table as t for each statement execute function events_changed();
