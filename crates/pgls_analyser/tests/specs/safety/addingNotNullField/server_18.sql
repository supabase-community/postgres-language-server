-- On Postgres 18, the note suggests a NOT VALID NOT NULL constraint instead of a CHECK constraint
-- server_version_num: 180000
-- expect_lint/addingNotNullField
ALTER TABLE users ALTER COLUMN email SET NOT NULL;
