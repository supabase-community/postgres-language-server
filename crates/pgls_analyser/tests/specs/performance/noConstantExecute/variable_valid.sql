-- A variable whose value isn't certainly the constant when EXECUTE runs it, or that several
-- statements run.
-- expect_no_diagnostics
create function f(n int, t text) returns void language plpgsql as $$
declare
  a text := 'select 1';
  b text;
  c text;
  e varchar := 'select 1';
  -- Run by two statements: a finding in it would repeat where it is written.
  s text := 'select 1';
begin
  a := 'select 2';
  execute a;
  if n > 0 then
    b := 'select 1';
  end if;
  execute b;
  c := 'select ' || n;
  execute c;
  execute t;
  execute e;
  execute s;
  execute s;
end
$$;
