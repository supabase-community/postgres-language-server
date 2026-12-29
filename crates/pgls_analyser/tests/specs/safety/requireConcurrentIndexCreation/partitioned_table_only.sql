-- An index ON ONLY a partitioned table isn't built on the partitions, so it takes no time.
-- section: up
create table events (id bigint, created_at timestamptz) partition by range (created_at);

-- section: down transaction:false
-- expect_no_diagnostics
create index events_created_at_idx on only events (created_at);
