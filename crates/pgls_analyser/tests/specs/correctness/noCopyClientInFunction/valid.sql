-- expect_no_diagnostics
create function f() returns void language plpgsql as $$
begin
  copy t from '/tmp/t.csv' with (format csv);
  copy t to '/tmp/t.csv';
  copy t to program 'gzip > /tmp/t.gz';
  execute 'copy t to ''/tmp/t.csv''';
  -- Only constant dynamic SQL is checked.
  execute 'copy t to ' || 'stdout';
end
$$;

create procedure p() language plpgsql as 'begin copy t from ''/tmp/t.csv''; end';
