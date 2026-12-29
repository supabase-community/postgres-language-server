-- A call of a function that only truncates a table leaves the catalog known to later
-- statements.
-- expect_lint/volatilityMismatch
create table check_con_tbl (f1 int);
create function truncate_in_subxact() returns void language plpgsql as $$
begin
  truncate check_con_tbl;
end $$;
select truncate_in_subxact();
create function check_con_function(check_con_tbl) returns bool as $$
begin
  raise notice 'input = %', row_to_json($1);
  return $1.f1 > 0;
end $$ language plpgsql immutable;
