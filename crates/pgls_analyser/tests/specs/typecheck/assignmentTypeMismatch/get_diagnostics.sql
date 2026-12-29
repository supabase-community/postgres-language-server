-- GET DIAGNOSTICS items assigned to variables that can't hold their values: ROW_COUNT is a
-- bigint, PG_ROUTINE_OID an oid, the others text.
create function typecheck_getdiag() returns int language plpgsql as $$
declare
  n int;
  ids int[];
  msg text;
  state varchar(5);
begin
  perform 1;
  -- expect_lint/assignmentTypeMismatch
  get diagnostics ids = row_count;
  -- expect_lint/assignmentTypeMismatch
  get current diagnostics n = row_count, ids = pg_routine_oid;
  get diagnostics msg = pg_context;
  begin
    perform 1 / 0;
  exception when others then
    get stacked diagnostics msg = message_text, state = returned_sqlstate, n = returned_sqlstate;
  end;
  return n;
end
$$;
