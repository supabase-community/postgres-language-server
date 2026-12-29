DO $$
DECLARE r record;
BEGIN
FOR r IN SELECT table_schema, table_name FROM information_schema.tables WHERE table_schema = 'public' LOOP
EXECUTE format('ANALYZE %I.%I', r.table_schema, r.table_name);
END LOOP;
END $$;
