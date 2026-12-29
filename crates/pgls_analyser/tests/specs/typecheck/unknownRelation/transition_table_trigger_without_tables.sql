-- The only trigger of the function has no transition tables, so a missing relation is reported.
-- expect_lint/unknownRelation
create table events (a int);
create function events_touched() returns trigger language plpgsql as $$
begin
  perform count(*) from new_rowz;
  return null;
end
$$;
create trigger events_touched after insert on events
  for each statement execute function events_touched();
