-- expect_no_diagnostics
create table t (a int);
-- The transition table t of the trigger hides the table t, and has the columns of the table
-- of the trigger.
create table events (a int, b int);
create function events_changed() returns trigger language plpgsql as $$
begin
  perform t.b from t;
  perform b from t;
  return null;
end
$$;
create trigger events_changed after insert on events
  referencing new table as t for each statement execute function events_changed();
