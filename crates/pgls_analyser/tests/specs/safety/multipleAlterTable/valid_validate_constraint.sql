-- expect_no_diagnostics
-- VALIDATE CONSTRAINT belongs in its own transaction, before or after other changes.
BEGIN;
ALTER TABLE authors ADD CONSTRAINT age_check CHECK (age > 0) NOT VALID;
COMMIT;
BEGIN;
ALTER TABLE authors VALIDATE CONSTRAINT age_check;
COMMIT;
ALTER TABLE books VALIDATE CONSTRAINT price_check;
ALTER TABLE books ADD COLUMN title text;
