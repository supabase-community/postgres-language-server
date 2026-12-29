-- expect_no_diagnostics
create table items (id int);
create function rttest(q text) returns setof int language plpgsql as $$
begin
  return query select 10;
  return query insert into items values (1) returning id;
  return query execute 'select 10';
  return query execute q;
end;
$$;
