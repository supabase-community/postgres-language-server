-- expect_lint/multipleAlterTable
ALTER TABLE authors ADD COLUMN age int;
ALTER TABLE authors VALIDATE CONSTRAINT age_check, ADD COLUMN name text;
