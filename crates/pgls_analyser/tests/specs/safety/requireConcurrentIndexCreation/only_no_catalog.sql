-- ONLY makes sense for a partitioned table, which Postgres can't index concurrently.
-- catalog: none
-- expect_no_diagnostics
create index events_created_at_idx on only events (created_at);
