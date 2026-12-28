-- expect_lint/requireStatementTimeout
SET LOCAL statement_timeout = '5s';
COMMIT;
ALTER TABLE users ADD COLUMN email TEXT;
