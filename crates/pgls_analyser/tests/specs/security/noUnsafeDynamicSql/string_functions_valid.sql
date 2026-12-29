-- expect_no_diagnostics
create function app.purge(tab text, keep boolean) returns void language plpgsql as $$
begin
  -- Quoted inside or outside, a cast to a type that isn't a string, conditions, and values
  -- that aren't the parameter.
  execute 'delete from ' || upper(quote_ident(tab));
  execute 'delete from ' || quote_ident(lower(tab));
  execute 'delete from ' || tab::regclass;
  execute 'delete from t where id = ' || tab::int;
  execute 'delete from t where id = ' || length(tab);
  execute 'delete from ' || nullif('t', tab);
  execute 'delete from ' || case when tab = 'a' then 't' else 'u' end;
  execute 'delete from ' || case tab when 'a' then 't' end;
  -- A function of the schema may quote the value.
  execute 'delete from ' || app.sanitize(tab);
end
$$;
