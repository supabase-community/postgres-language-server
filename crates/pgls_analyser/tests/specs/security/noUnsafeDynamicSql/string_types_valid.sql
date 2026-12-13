-- expect_no_diagnostics
create domain app.id as int;
create function app.purge(id app.id) returns void language plpgsql as $$
begin
  execute 'delete from t where id = ' || id;
end
$$;
