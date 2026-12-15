-- expect_lint/noAutomaticVariableAssignment
-- expect_lint/noAutomaticVariableAssignment
-- expect_lint/noAutomaticVariableAssignment
-- expect_lint/noAutomaticVariableAssignment
-- expect_lint/noAutomaticVariableAssignment
-- By INTO, GET DIAGNOSTICS and a nested loop, in a nested block and a handler, FOUND, in a DO
-- block and a quoted body.
create function f() returns void language plpgsql as $$
begin
  for i in 1..3 loop
    select 1, 2 into i, i;
    begin
      get diagnostics i = row_count;
    exception when others then
      for i in select 1 loop
      end loop;
    end;
  end loop;
end
$$;

do $$
begin
  found := true;
end
$$;

create function g() returns void language plpgsql as 'begin for i in 1..3 loop i := 0; end loop; end';
