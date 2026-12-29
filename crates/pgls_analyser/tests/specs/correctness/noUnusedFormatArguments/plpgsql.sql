-- Calls in PL/pgSQL bodies.
create function audit(tbl text, id int) returns void language plpgsql as $$
begin
  -- expect_lint/noUnusedFormatArguments
  execute format('delete from %I', tbl, id);
  begin
    execute format('delete from %I where id = %s', tbl, id);
  exception when others then
    -- expect_lint/noUnusedFormatArguments
    raise notice '%', format('failed on %s', tbl, sqlerrm);
  end;
end
$$;

-- The statements and expressions of DO blocks too.
do $$
begin
  -- expect_lint/noUnusedFormatArguments
  perform format('%2$s', 'unused', 'used');
end
$$;
