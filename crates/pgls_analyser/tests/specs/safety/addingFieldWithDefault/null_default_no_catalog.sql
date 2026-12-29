-- DEFAULT NULL needs no rewrite in any version.
-- expect_no_diagnostics
-- catalog: none
alter table core_recipe add column note text default null;
