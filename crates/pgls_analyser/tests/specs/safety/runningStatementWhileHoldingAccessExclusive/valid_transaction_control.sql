-- expect_no_diagnostics
BEGIN;
ALTER TABLE authors ADD COLUMN email text;
SAVEPOINT a;
SET search_path = app;
RELEASE a;
COMMIT;
BEGIN;
ALTER TABLE authors ADD COLUMN name text;
ROLLBACK;
