CREATE TABLE t (a int, EXCLUDE USING gist (a WITH OPERATOR(pg_catalog.&&), b WITH =));
