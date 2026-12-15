-- A DO block runs with the migration, but Postgres can't create an index concurrently in it.
do $$
begin
  -- expect_lint/requireConcurrentIndexCreation
  create index users_email_idx on users (email);
  -- A table that the block created is new.
  create table scratch (id int8);
  create index scratch_id_idx on scratch (id);
end $$;

-- A function body runs when the function is called.
create function index_users() returns void language plpgsql as $$
begin
  create index users_name_idx on users (name);
end $$;
