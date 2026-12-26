-- expect_no_diagnostics
-- SET lasts for the session.
SET statement_timeout = '5s';
BEGIN;
ALTER TABLE users ADD COLUMN email TEXT;
COMMIT;
BEGIN;
ALTER TABLE orders ADD COLUMN note TEXT;
COMMIT;
