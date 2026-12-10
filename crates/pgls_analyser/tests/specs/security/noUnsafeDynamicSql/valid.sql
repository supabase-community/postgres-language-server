-- expect_no_diagnostics
create function app.purge(tab text, n int, ids text[], out deleted text, sanitized text)
language plpgsql as $$
declare
  v text := 'x';
begin
  -- Quoted, formatted, or passed with USING.
  execute 'delete from ' || quote_ident(tab);
  execute 'delete from t where name = ' || quote_literal(tab) || ' or name = ' || quote_nullable(tab);
  execute format('delete from %I', tab);
  execute format('delete from %I where name = %L', tab, tab);
  -- A format string that isn't a literal.
  execute format(tab, n);
  execute 'delete from t where name = $1' using tab;
  -- Not a string.
  execute 'delete from t where id = ' || n;
  execute 'delete from t where id = any(''' || ids || ''')';
  -- Not a parameter: variables aren't followed.
  execute 'delete from ' || v;
  -- An OUT parameter, and a parameter that the function assigns.
  execute 'select ' || deleted;
  sanitized := quote_ident(sanitized);
  execute 'delete from ' || sanitized;
  -- Not an operand of the concatenation: function calls and casts aren't followed.
  execute 'delete from ' || upper(tab);
  execute 'delete from ' || tab::regclass;
  -- Static SQL.
  delete from t where name = tab;
end
$$;

-- A DO block has no parameters.
do $$
declare tab text := 't';
begin
  execute 'truncate ' || tab;
end
$$;
