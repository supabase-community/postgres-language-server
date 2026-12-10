-- A transition table is never schema-qualified, nor the target of INSERT, UPDATE or DELETE.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table t (a int);
create table events (a int, b int);
create function events_changed() returns trigger language plpgsql as $$
begin
  perform b from public.t;
  update t set b = 1;
  return null;
end
$$;
create trigger events_changed after insert on events
  referencing new table as t for each statement execute function events_changed();
