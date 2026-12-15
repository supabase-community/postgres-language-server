-- A DO block runs with the migration. A function body runs when the function is called.
do $$
begin
  -- expect_lint/banDropColumn
  alter table books drop column isbn;
  -- expect_lint/banDropColumn
  execute 'alter table authors drop column email';
end $$;

create function drop_isbn() returns void language plpgsql as $$
begin
  alter table books drop column isbn;
end $$;
