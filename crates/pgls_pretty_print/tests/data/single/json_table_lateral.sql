SELECT * FROM t, LATERAL JSON_TABLE(t.j, '$' COLUMNS (a int)) jt;
