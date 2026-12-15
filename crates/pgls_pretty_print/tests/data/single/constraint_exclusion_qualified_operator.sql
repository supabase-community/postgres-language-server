CREATE TABLE t (a int, b int, c int, EXCLUDE USING gist (a WITH OPERATOR(pg_catalog.&&), b WITH s.=, c WITH =));
