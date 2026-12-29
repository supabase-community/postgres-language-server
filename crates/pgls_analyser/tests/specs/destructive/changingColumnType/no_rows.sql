-- Foreign tables and composite types store no rows. With CASCADE, Postgres rewrites the tables of
-- the type.
alter foreign table ft alter column a type bigint;
alter type address alter attribute zip type bigint;
-- expect_lint/changingColumnType
alter type address alter attribute zip type bigint cascade;
