-- PL/pgSQL runs the statements of a body from a function, never at the top level.
do $$
begin
  -- expect_lint/banConcurrentIndexCreationInTransaction
  create index concurrently users_email_idx on users (email);
  -- expect_lint/banConcurrentIndexCreationInTransaction
  execute 'drop index concurrently users_email_idx';
  create index users_name_idx on users (name);
end $$;

create function reindex_users() returns void language plpgsql as $$
begin
  -- expect_lint/banConcurrentIndexCreationInTransaction
  reindex index concurrently users_name_idx;
end $$;

-- Also when the procedure is called outside of a transaction block.
create procedure index_users() language plpgsql as $$
begin
  -- expect_lint/banConcurrentIndexCreationInTransaction
  execute 'create index concurrently users_id_idx on users (id)';
end $$;

call index_users();
